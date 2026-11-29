//! What only the source's own markup tells (acquisition README, "Source adapter interface"):
//! where the contents pages are, the contents entries, what a page is, and the hints for the
//! front matter. Synchronous and pure over page text, so it is tested on fixtures. The real
//! adapter is written against the first fixture set from the owner's account; until then the
//! executor runs against test adapters.

use domain_classify::Hints;
use domain_structure::TocEntry;

/// Why a page cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdapterError {
    /// The markup is not the layout the adapter knows (drift).
    #[error("the page does not have the expected layout")]
    Layout,
}

/// What a chapter page is, by the adapter's markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageClass {
    /// A page with content to read.
    Text,
    /// Served with no content (the hash is the evidence).
    Empty,
    /// The source shows a placeholder until earlier chapters are completed there.
    Locked,
    /// A challenge or block page served with status 200 (sentinel title): not content.
    BotBlock,
}

pub trait SourceAdapter: Send + Sync {
    /// The paths of the contents pages beyond the landing page itself, in order (pagination).
    /// Empty when the contents sit on the landing page.
    ///
    /// # Errors
    /// [`AdapterError::Layout`] when the landing page has no recognisable contents.
    fn toc_pages(&self, landing: &str) -> Result<Vec<String>, AdapterError>;

    /// The contents entries of one page (the landing page or one of `toc_pages`), in source
    /// order.
    ///
    /// # Errors
    /// [`AdapterError::Layout`] when the page is not a contents page.
    fn toc_entries(&self, page: &str) -> Result<Vec<TocEntry>, AdapterError>;

    /// What a chapter page is.
    fn classify(&self, page: &str) -> PageClass;

    /// The title and author the source gives, to recognise echoes in the front matter.
    fn hints(&self, landing: &str) -> Hints;
}

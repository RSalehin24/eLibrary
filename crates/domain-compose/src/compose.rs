//! The composition pipeline: contents to a tree skeleton, pages to blocks, landing page to
//! front and back matter, every block into the ledger.

use std::collections::{BTreeMap, BTreeSet};

use domain_classify::{
    BackLexicons, Context, Lexicons, Params, Placed, classify_back, classify_front, dispose,
    place_back, place_front,
};
use domain_document::{
    Block, BlockId, ChromeBlock, Confidence, ConservationFailure, FrontSlot, Ledger, LedgerError,
    Node, Page, PageRef, ReasonCode, SectionTree, SourceRef, TocPolicy, TreeIssue,
};
use domain_parse::{ExtractError, ExtractRules, ParseError, extract, parse};
use domain_structure::{
    Ambiguity, Excluded, PageBody, TocRules, TypeB, TypeBInput, TypeBRules, attach, build_type_a,
    build_type_b,
};
use domain_text::DisplayText;

use crate::manifest::{LeafState, Manifest, PageEntry};
use crate::regions::split;
use crate::single::split_single;

/// Reads a cached page body by its manifest entry; `None` when the file is gone.
pub type Loader<'a> = dyn FnMut(&PageEntry) -> Option<String> + 'a;

/// What the ruleset and the adapter give the composer.
pub struct Rules<'a> {
    pub toc: TocRules,
    /// Boundary inference for a source with no contents list.
    pub type_b: TypeBRules,
    pub extract: ExtractRules,
    pub front: Lexicons,
    pub back: BackLexicons,
    pub params: Params,
    /// The title of the i-th (0-based) of n unnamed back sections, in the book's language.
    pub unnamed_back: &'a dyn Fn(usize, usize) -> DisplayText,
    /// The confidence recorded as evidence for back sections.
    pub back_confidence: Confidence,
}

/// Why a page gave no blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFailure {
    /// The cache file named by the manifest is gone.
    Missing,
    Parse(ParseError),
    Extract(ExtractError),
}

/// Something the curate job must show to a person or act on; none of them is silent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    /// A page could not be read.
    Unreadable {
        path: String,
        failure: ReadFailure,
    },
    /// The source shows a placeholder until earlier chapters are completed there.
    Locked {
        path: String,
    },
    Unreachable {
        path: String,
    },
    /// A leaf of the contents has no entry in the manifest.
    NotFetched {
        path: String,
    },
    /// The finished tree broke a validator.
    Tree(TreeIssue),
}

/// REQ-ING-018: every leaf of the contents is fetched or recorded empty at the source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Completeness {
    /// Leaves of the contents.
    pub expected: usize,
    pub fetched: usize,
    pub empty_at_source: usize,
    /// Leaves that are neither, by source path; must be empty to build.
    pub missing: Vec<String>,
}

impl Completeness {
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }
}

/// The landing page's two regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Front,
    Back,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ComposeError {
    /// The contents lists entries but none is a chapter.
    #[error("the source contents has no chapter")]
    NoContents,
    /// A source with no contents list has no book title to name its chapter after.
    #[error("the source gives no title")]
    NoTitle,
    /// A source with no contents list has no body text on its page.
    #[error("the page has no body")]
    NoBody,
    /// The inferred chapter boundaries are inconsistent; review decides (INV-ING-017).
    #[error("the inferred structure is ambiguous")]
    Ambiguous(Ambiguity),
    #[error("the landing page cannot be read")]
    LandingUnavailable(ReadFailure),
    /// The region cannot be labelled (no legal sequence), or the labels do not fit the blocks.
    #[error("the {0:?} region cannot be classified")]
    Classify(Region),
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    /// A block was lost on the way: an invariant violation, never a pass.
    #[error("conservation failed: {0:?}")]
    Conservation(ConservationFailure),
}

/// The result of composing one book.
#[derive(Debug, Clone)]
pub struct Composed {
    pub tree: SectionTree,
    /// Every content block of every page read, by id.
    pub blocks: BTreeMap<BlockId, Block>,
    /// Contents entries that are not chapters, with why.
    pub excluded: Vec<Excluded>,
    /// Manifest pages no node of the tree asked for; they were not read.
    pub unused_pages: Vec<String>,
    pub completeness: Completeness,
    pub issues: Vec<Issue>,
    /// Verified: every block is placed in the tree or dropped with a reason.
    pub ledger: Ledger,
}

fn page_ref(entry: &PageEntry) -> PageRef {
    PageRef {
        url_key: entry.url_key.clone(),
        sha256: entry.sha256.clone(),
    }
}

fn read(
    entry: &PageEntry,
    rules: &ExtractRules,
    load: &mut Loader<'_>,
) -> Result<Page, ReadFailure> {
    let html = load(entry).ok_or(ReadFailure::Missing)?;
    let dom = parse(&html).map_err(ReadFailure::Parse)?;
    extract(&dom, &page_ref(entry), rules).map_err(ReadFailure::Extract)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Fetched,
    Empty,
    Missing,
}

/// One chapter page: its page when it has blocks, and how it counts.
struct Read {
    outcome: Outcome,
    page: Option<Page>,
    issue: Option<Issue>,
}

fn unread(outcome: Outcome, issue: Issue) -> Read {
    Read {
        outcome,
        page: None,
        issue: Some(issue),
    }
}

fn read_chapter(entry: &PageEntry, rules: &ExtractRules, load: &mut Loader<'_>) -> Read {
    let path = entry.url_key.clone();
    match entry.state {
        LeafState::EmptyAtSource => Read {
            outcome: Outcome::Empty,
            page: None,
            issue: None,
        },
        LeafState::Locked => unread(Outcome::Missing, Issue::Locked { path }),
        LeafState::Unreachable => unread(Outcome::Missing, Issue::Unreachable { path }),
        LeafState::Text => match read(entry, rules, load) {
            Ok(page) if page.blocks.is_empty() => Read {
                outcome: Outcome::Empty,
                page: Some(page),
                issue: None,
            },
            Ok(page) => Read {
                outcome: Outcome::Fetched,
                page: Some(page),
                issue: None,
            },
            Err(failure) => unread(Outcome::Missing, Issue::Unreadable { path, failure }),
        },
    }
}

/// The source paths of the tree's nodes, with whether the node is a leaf.
fn node_paths(tree: &SectionTree) -> Vec<(String, bool)> {
    let paths = tree
        .nodes()
        .into_iter()
        .filter_map(|(_, node)| match &node.source {
            SourceRef::Toc { path } => Some((path.clone(), node.children.is_empty())),
            SourceRef::Inferred { .. } => None,
        });
    paths.collect()
}

#[derive(Default)]
struct Body {
    pages: Vec<Page>,
    bodies: BTreeMap<String, PageBody>,
    issues: Vec<Issue>,
    completeness: Completeness,
    unused: Vec<String>,
}

fn count(completeness: &mut Completeness, (path, outcome): (&str, Outcome)) {
    completeness.expected += 1;
    match outcome {
        Outcome::Fetched => completeness.fetched += 1,
        Outcome::Empty => completeness.empty_at_source += 1,
        Outcome::Missing => completeness.missing.push(path.to_owned()),
    }
}

fn absent(path: &str) -> Read {
    unread(
        Outcome::Missing,
        Issue::NotFetched {
            path: path.to_owned(),
        },
    )
}

fn read_node(
    body: &mut Body,
    (path, leaf, entry): (&str, bool, Option<&PageEntry>),
    (rules, load): (&ExtractRules, &mut Loader<'_>),
) {
    let done = entry.map_or_else(|| absent(path), |e| read_chapter(e, rules, load));
    // A parent page is optional: only a leaf must be there.
    let silent = entry.is_none() && !leaf;
    body.issues.extend(done.issue.filter(|_| !silent));
    if leaf {
        count(&mut body.completeness, (path, done.outcome));
    }
    add_page(body, path, (done.outcome, done.page));
}

fn read_body(
    (skeleton, manifest): (&SectionTree, &Manifest),
    rules: &ExtractRules,
    load: &mut Loader<'_>,
) -> Body {
    let entries: BTreeMap<&str, &PageEntry> = manifest
        .pages
        .iter()
        .map(|p| (p.url_key.as_str(), p))
        .collect();
    let paths = node_paths(skeleton);
    let asked: BTreeSet<&str> = paths.iter().map(|(p, _)| p.as_str()).collect();
    let unused = entries.keys().filter(|p| !asked.contains(*p));
    let mut body = Body {
        unused: unused.map(|p| (*p).to_owned()).collect(),
        ..Body::default()
    };
    for (path, leaf) in &paths {
        let entry = entries.get(path.as_str()).copied();
        read_node(&mut body, (path, *leaf, entry), (rules, load));
    }
    body
}

fn add_page(body: &mut Body, path: &str, (outcome, page): (Outcome, Option<Page>)) {
    match outcome {
        Outcome::Fetched => {
            let ids = page
                .iter()
                .flat_map(|p| p.blocks.iter().map(|b| b.id))
                .collect();
            body.bodies.insert(path.to_owned(), PageBody::Blocks(ids));
        }
        Outcome::Empty => {
            body.bodies.insert(path.to_owned(), PageBody::Empty);
        }
        Outcome::Missing => {}
    }
    body.pages.extend(page);
}

fn read_landing(
    entry: &PageEntry,
    rules: &ExtractRules,
    load: &mut Loader<'_>,
) -> Result<Page, ComposeError> {
    match entry.state {
        LeafState::Text => read(entry, rules, load).map_err(ComposeError::LandingUnavailable),
        LeafState::EmptyAtSource => Ok(Page {
            origin: page_ref(entry),
            blocks: Vec::new(),
            chrome: Vec::new(),
        }),
        LeafState::Locked | LeafState::Unreachable => {
            Err(ComposeError::LandingUnavailable(ReadFailure::Missing))
        }
    }
}

fn front_of(
    blocks: &[Block],
    manifest: &Manifest,
    rules: &Rules<'_>,
) -> Result<Placed<FrontSlot>, ComposeError> {
    if blocks.is_empty() {
        return Ok(Placed {
            items: Vec::new(),
            drops: Vec::new(),
        });
    }
    let fail = || ComposeError::Classify(Region::Front);
    let classified = classify_front(blocks, &rules.front, &manifest.hints).ok_or_else(fail)?;
    let ctx = Context {
        params: rules.params,
        linked_toc: true,
        elsewhere: &[],
    };
    let disposed = dispose(blocks, &classified.decisions, &ctx).ok_or_else(fail)?;
    Ok(place_front(manifest.book, blocks, &disposed))
}

fn back_of(
    blocks: &[Block],
    manifest: &Manifest,
    rules: &Rules<'_>,
) -> Result<Placed<Node>, ComposeError> {
    if blocks.is_empty() {
        return Ok(Placed {
            items: Vec::new(),
            drops: Vec::new(),
        });
    }
    let fail = || ComposeError::Classify(Region::Back);
    let classified = classify_back(blocks, &rules.back).ok_or_else(fail)?;
    let ctx = Context {
        params: rules.params,
        linked_toc: true,
        elsewhere: &[],
    };
    let disposed = dispose(blocks, &classified.decisions, &ctx).ok_or_else(fail)?;
    Ok(place_back(
        manifest.book,
        (blocks, &disposed),
        (rules.unnamed_back, rules.back_confidence),
    ))
}

fn account(
    tree: &SectionTree,
    pages: &[Page],
    drops: Vec<(BlockId, ReasonCode)>,
) -> Result<Ledger, ComposeError> {
    let mut ledger = Ledger::from_input(pages.iter().flat_map(Page::all_ids))?;
    tree.place_in(&mut ledger)?;
    let chrome = pages.iter().flat_map(|p| p.chrome.iter());
    for ChromeBlock { id, .. } in chrome {
        ledger.drop_block(*id, ReasonCode::SourceChrome)?;
    }
    for (id, reason) in drops {
        ledger.drop_block(id, reason)?;
    }
    ledger.verify().map_err(ComposeError::Conservation)?;
    Ok(ledger)
}

fn regions(
    landing: &Page,
    manifest: &Manifest,
    rules: &Rules<'_>,
) -> Result<(Placed<FrontSlot>, Placed<Node>), ComposeError> {
    let (front, back) = split(&landing.blocks, &landing.chrome);
    Ok((
        front_of(&front, manifest, rules)?,
        back_of(&back, manifest, rules)?,
    ))
}

/// Composes one book from its manifest: a source with a contents list is Type A, one with an
/// empty list is Type B (its landing page is the whole book).
///
/// # Errors
/// [`ComposeError`] when the contents has no chapter, the landing page cannot be read, a region
/// cannot be labelled, the inferred structure is ambiguous, or a block is lost (a bug, reported
/// rather than passed).
pub fn compose(
    manifest: &Manifest,
    rules: &Rules<'_>,
    load: &mut Loader<'_>,
) -> Result<Composed, ComposeError> {
    if manifest.toc.is_empty() {
        return compose_single(manifest, rules, load);
    }
    let built = build_type_a(manifest.book, &manifest.toc, &rules.toc);
    let mut tree = built.tree;
    if tree.body.is_empty() {
        return Err(ComposeError::NoContents);
    }
    let body = read_body((&tree, manifest), &rules.extract, load);
    attach(&mut tree, body.bodies);
    let landing = read_landing(&manifest.landing, &rules.extract, load)?;
    let (front, back) = regions(&landing, manifest, rules)?;
    tree.front = front.items;
    tree.back = back.items;
    tree.toc = TocPolicy::FromTree;
    let mut pages = body.pages;
    pages.push(landing);
    let drops = front.drops.into_iter().chain(back.drops).collect();
    let ledger = account(&tree, &pages, drops)?;
    let mut issues = body.issues;
    issues.extend(tree.validate().into_iter().map(Issue::Tree));
    Ok(Composed {
        tree,
        blocks: block_map(pages),
        excluded: built.excluded,
        unused_pages: body.unused,
        completeness: body.completeness,
        issues,
        ledger,
    })
}

/// The body's chapters, inferred from the blocks; an inconsistent set is returned for review.
fn infer_body(
    manifest: &Manifest,
    rules: &Rules<'_>,
    body: &[Block],
) -> Result<SectionTree, ComposeError> {
    let title = manifest.hints.title.clone().ok_or(ComposeError::NoTitle)?;
    if body.is_empty() {
        return Err(ComposeError::NoBody);
    }
    let input = TypeBInput {
        book: manifest.book,
        title: &title,
        blocks: body,
    };
    match build_type_b(&input, &rules.type_b) {
        TypeB::Tree(tree) => Ok(tree),
        TypeB::Ambiguous(found) => Err(ComposeError::Ambiguous(found)),
    }
}

/// Type B: the landing page alone, cut into front, body and back, the body's chapters inferred.
fn compose_single(
    manifest: &Manifest,
    rules: &Rules<'_>,
    load: &mut Loader<'_>,
) -> Result<Composed, ComposeError> {
    if manifest.hints.title.is_none() {
        return Err(ComposeError::NoTitle);
    }
    let landing = read_landing(&manifest.landing, &rules.extract, load)?;
    let cut = split_single(
        &landing.blocks,
        (&rules.front, &rules.back),
        (&manifest.hints, &rules.type_b.boundary),
    );
    let mut tree = infer_body(manifest, rules, &cut.body)?;
    let front = front_of(&cut.front, manifest, rules)?;
    let back = back_of(&cut.back, manifest, rules)?;
    tree.front = front.items;
    tree.back = back.items;
    tree.toc = TocPolicy::FromTree;
    let pages = vec![landing];
    let drops = front.drops.into_iter().chain(back.drops).collect();
    let ledger = account(&tree, &pages, drops)?;
    Ok(single_result(manifest, (tree, pages), ledger))
}

fn single_result(
    manifest: &Manifest,
    (tree, pages): (SectionTree, Vec<Page>),
    ledger: Ledger,
) -> Composed {
    let issues = tree.validate().into_iter().map(Issue::Tree).collect();
    Composed {
        tree,
        blocks: block_map(pages),
        excluded: Vec::new(),
        unused_pages: manifest.pages.iter().map(|p| p.url_key.clone()).collect(),
        completeness: Completeness {
            expected: 1,
            fetched: 1,
            ..Completeness::default()
        },
        issues,
        ledger,
    }
}

fn block_map(pages: Vec<Page>) -> BTreeMap<BlockId, Block> {
    let blocks = pages.into_iter().flat_map(|p| p.blocks);
    blocks.map(|b| (b.id, b)).collect()
}

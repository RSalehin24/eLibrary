//! The composer (ingestion acquisition README, "Scrape manifest"): turns a scrape manifest and
//! the cached page bodies into blocks, a section tree and a verified conservation ledger. Pure
//! apart from the page loader the caller passes in; every step is a function of its inputs.
//!
//! Type A only: a source with a linked table of contents. A source without one needs the
//! Type B path, which is not wired here.

mod compose;
mod facts;
mod manifest;
mod regions;
mod validate;

pub use compose::{
    Completeness, ComposeError, Composed, Issue, Loader, ReadFailure, Rules, compose,
};
pub use facts::{BookFacts, Edition, EntityRules, facts_of};
pub use manifest::{LeafState, Manifest, PageEntry};
pub use validate::{Finding, ReviewKind, Status, Validation, validate};

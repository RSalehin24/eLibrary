//! The composer (ingestion acquisition README, "Scrape manifest"): turns a scrape manifest and
//! the cached page bodies into blocks, a section tree and a verified conservation ledger. Pure
//! apart from the page loader the caller passes in; every step is a function of its inputs.
//!
//! A source with a linked table of contents is Type A; one with an empty list is Type B, its
//! landing page cut into front, body and back (`single`) and the chapters inferred.

mod compose;
mod facts;
mod manifest;
mod regions;
mod single;
mod validate;

pub use compose::{
    Completeness, ComposeError, Composed, Issue, Loader, ReadFailure, Rules, compose,
};
pub use facts::{BookFacts, Edition, EntityRules, facts_of};
pub use manifest::{LeafState, Manifest, PageEntry};
pub use single::{Regions, split_single};
pub use validate::{Finding, ReviewKind, Status, Validation, validate};

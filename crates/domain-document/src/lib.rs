//! The document model of the ingestion pipeline, pure and free of I/O (planning: block-ir,
//! REQ-ING-013, 014; INV-ING-014): the block intermediate representation and the conservation
//! ledger that proves no block was lost silently.

mod block;
mod ledger;

pub use block::{
    Block, BlockId, BlockKind, ChromeBlock, ChromeReason, HeadingLevel, Marks, Origin, Page,
    PageRef,
};
pub use ledger::{ConservationFailure, Ledger, LedgerError, Location, ReasonCode};

//! Structure reconstruction, pure (planning: structure README, REQ-ING-015, 016; INV-ING-016):
//! the source's own table of contents becomes a [`domain_document::SectionTree`] skeleton, and
//! the blocks of each page are attached to it afterwards.

mod attach;
mod navigation;
mod section_id;
mod type_a;

pub use attach::{PageBody, attach};
pub use navigation::{FrontLabels, NavItem, Navigation, Part};
pub use section_id::section_id;
pub use type_a::{Excluded, ExcludedReason, TocEntry, TocRules, TypeA, build_type_a};

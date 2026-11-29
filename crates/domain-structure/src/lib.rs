//! Structure reconstruction, pure (planning: structure README, REQ-ING-015, 016; INV-ING-016):
//! the source's own table of contents becomes a [`domain_document::SectionTree`] skeleton, and
//! the blocks of each page are attached to it afterwards.

mod attach;
mod boundary;
mod navigation;
mod section_id;
mod shape;
mod type_a;
mod type_b;

pub use attach::{PageBody, attach};
pub use boundary::{BoundaryRules, Scored, Signal, score_blocks};
pub use navigation::{FrontLabels, NavItem, Navigation, Part};
pub use section_id::section_id;
pub use shape::{Nesting, Shape, classify_shape};
pub use type_a::{Excluded, ExcludedReason, TocEntry, TocRules, TypeA, build_type_a};
pub use type_b::{Ambiguity, Problem, TypeB, TypeBInput, TypeBRules, build_type_b};

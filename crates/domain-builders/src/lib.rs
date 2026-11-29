//! EPUB builders, pure (planning: builder README): deterministic functions from the curated
//! document to the files of the package. This crate starts with the navigation documents, which
//! are rendered from the one `Navigation` value so the nav document and the NCX cannot disagree
//! (INV-ING-015).

mod nav;
mod package;
mod xml;

pub use nav::{NavMeta, nav_xhtml, ncx, page_href};
pub use package::{MAX_FILES, PackageError, PackageFile, write_package};

//! EPUB builders, pure (planning: builder README): deterministic functions from the curated
//! document to the files of the package. This crate starts with the navigation documents, which
//! are rendered from the one `Navigation` value so the nav document and the NCX cannot disagree
//! (INV-ING-015).

mod assemble;
mod nav;
mod opf;
mod package;
mod pages;
mod wellformed;
mod xml;

pub use assemble::{BookMeta, BuildError, BuildInput, Cover, Font, Labels, assemble};
pub use nav::{NavMeta, nav_xhtml, ncx, page_file, page_href};
pub use opf::{
    Contributor, ManifestItem, OpfError, OpfMeta, Role, Series, container_xml, identifier, opf,
};
pub use package::{MAX_FILES, PackageError, PackageFile, write_package};
pub use pages::{PageStyle, book_info_page, chapter_page, contents_page, title_page};
pub use wellformed::{
    MAX_DEPTH, Reason as WellFormedReason, WellFormedError, check as check_well_formed,
};

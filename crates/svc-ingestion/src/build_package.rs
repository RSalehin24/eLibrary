//! Turns a curated document into a verified EPUB (builder README, "Validation gate"): assemble
//! the package files, audit them against the tree they were built from, and write the archive.
//! Pure and deterministic; the `build` executor adds epubcheck, storage and the job record around
//! it. A document with no title cannot be built, and a package with any audit finding is never
//! returned.

use contracts_ids::{BookId, VersionId};
use domain_builders::{
    AuditRules, BookMeta, BuildInput, Contributor, Finding, Labels, PackageFile, Role, assemble,
    audit, write_package,
};
use domain_structure::{FrontLabels, Navigation};

use crate::curated_read::{CreditRole, Document};
use crate::ruleset_files::PageLabels;

/// What a build needs besides the document.
#[derive(Debug, Clone, Copy)]
pub struct Params<'a> {
    pub labels: &'a PageLabels,
    /// The book's language, `bn` or `en`.
    pub language: &'a str,
    /// `YYYY-MM-DDThh:mm:ssZ`, fixed by the caller so equal input gives equal bytes.
    pub modified: &'a str,
    /// The audit's threshold for an empty chapter; 0 turns it off.
    pub min_chapter_chars: usize,
}

/// A package that passed the audit.
#[derive(Debug, Clone)]
pub struct Built {
    pub files: Vec<PackageFile>,
    /// The archive written from `files`.
    pub epub: Vec<u8>,
}

/// Why no package came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildFailure {
    /// The source gave no title, so the package has none.
    NoTitle,
    /// The builder refused the document.
    Assemble(String),
    /// The archive could not be written.
    Package(String),
    /// The audit found these.
    Audit(Vec<Finding>),
}

fn role_of(role: CreditRole) -> Role {
    match role {
        CreditRole::Writer => Role::Author,
        CreditRole::Translator => Role::Translator,
        CreditRole::Editor => Role::Editor,
        CreditRole::Compiler => Role::Compiler,
    }
}

fn meta_of(doc: &Document, params: &Params<'_>) -> Option<BookMeta> {
    Some(BookMeta {
        title: doc.title.clone()?,
        language: params.language.to_owned(),
        contributors: doc
            .credits
            .iter()
            .map(|c| Contributor {
                name: c.name.clone(),
                role: role_of(c.role),
            })
            .collect(),
        publisher: doc.publisher.clone(),
        date: doc.date.clone(),
        series: None,
        modified: params.modified.to_owned(),
    })
}

fn labels_of(labels: &PageLabels) -> Labels {
    Labels {
        contents: labels.contents.clone(),
        dedication: labels.dedication.clone(),
        book_info: labels.book_info.clone(),
        others: labels.others.clone(),
    }
}

/// Builds and audits the package of `doc` for `ids` (book, version).
///
/// # Errors
/// [`BuildFailure`]: no title, a document the builder refuses, an archive that cannot be
/// written, or any audit finding.
pub fn build(
    doc: &Document,
    ids: (BookId, VersionId),
    params: &Params<'_>,
) -> Result<Built, BuildFailure> {
    let meta = meta_of(doc, params).ok_or(BuildFailure::NoTitle)?;
    let labels = labels_of(params.labels);
    let input = BuildInput {
        book: ids.0,
        version: ids.1,
        meta: &meta,
        labels: &labels,
        tree: &doc.tree,
        blocks: &doc.blocks,
        book_info: &[],
        cover: None,
        fonts: &[],
    };
    let files = assemble(&input).map_err(|e| BuildFailure::Assemble(e.to_string()))?;
    let front = FrontLabels {
        dedication: labels.dedication.clone(),
        book_info: labels.book_info.clone(),
    };
    let navigation = Navigation::from_tree(&doc.tree, &front);
    let rules = AuditRules {
        min_chapter_chars: params.min_chapter_chars,
    };
    let findings = audit(&files, &navigation, rules);
    if !findings.is_empty() {
        return Err(BuildFailure::Audit(findings));
    }
    let epub = write_package(&files).map_err(|e| BuildFailure::Package(e.to_string()))?;
    Ok(Built { files, epub })
}

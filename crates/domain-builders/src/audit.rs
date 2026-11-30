//! The in-process audit of a built package (builder README, "Validation gate", checks 1 to 3):
//! it reads the files as written, not the builder's intermediate values, so a bug in a builder
//! cannot hide from it. It reports every finding, never stops at the first, and changes nothing.
//!
//! This module holds the package-level checks: file names, well-formedness, the container, the
//! manifest and spine, and the navigation documents against the tree's [`Navigation`]. Links and
//! pages are in `audit_links`.

use std::collections::{BTreeMap, BTreeSet};

use domain_structure::Navigation;

use crate::audit_links::{check_links, check_pages};
use crate::nav::{clamped, page_file, page_href};
use crate::package::PackageFile;
use crate::wellformed::{Item, parse};

/// What the audit refuses to pass; one value per kind of check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Check {
    /// A file name that is not safe or repeats another (case-insensitive).
    Name,
    /// An XHTML, OPF, nav, NCX or container file that is not well-formed XML.
    WellFormed,
    /// `META-INF/container.xml` does not name a package document that exists.
    Container,
    /// The manifest, its files and the package disagree.
    Manifest,
    /// The spine is not the tree's page order.
    Spine,
    /// The navigation document is not the tree's navigation.
    Nav,
    /// The NCX is not the navigation document.
    Ncx,
    /// The contents page is not the tree's body entries.
    Contents,
    /// A reference that leaves the package.
    External,
    /// A reference that names no file or no id.
    Link,
    /// A page with no text and no image.
    BlankPage,
    /// A chapter with less text than the configured minimum.
    EmptyChapter,
}

/// One thing wrong, with the file it was found in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub check: Check,
    pub path: String,
    pub detail: String,
}

/// The one configured threshold of the audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditRules {
    /// A body or back chapter with fewer characters of text than this (headings not counted) is
    /// empty; 0 turns the check off.
    pub min_chapter_chars: usize,
}

/// The package files by path and the XML items of those that parse.
pub(crate) struct Package<'a> {
    pub(crate) files: BTreeMap<&'a str, &'a PackageFile>,
    pub(crate) docs: BTreeMap<&'a str, Vec<Item>>,
    pub(crate) findings: Vec<Finding>,
}

impl Package<'_> {
    pub(crate) fn report(&mut self, (check, path): (Check, &str), detail: impl Into<String>) {
        self.findings.push(Finding {
            check,
            path: path.to_owned(),
            detail: detail.into(),
        });
    }
}

/// Audits the files `assemble` returned against the navigation they were built from.
#[must_use]
pub fn audit(files: &[PackageFile], navigation: &Navigation, rules: AuditRules) -> Vec<Finding> {
    let mut package = Package {
        files: files.iter().map(|f| (f.path.as_str(), f)).collect(),
        docs: BTreeMap::new(),
        findings: Vec::new(),
    };
    check_names(files, &mut package);
    read_documents(files, &mut package);
    check_package(&mut package, navigation);
    check_navigation(&mut package, navigation);
    check_links(&mut package);
    check_pages(&mut package, (navigation, rules));
    package.findings
}

const MAX_PATH_BYTES: usize = 1024;
const MAX_NAME_BYTES: usize = 255;

fn safe_name(path: &str) -> bool {
    let parts_fine = path.split('/').all(|part| {
        !part.is_empty() && part != "." && part != ".." && part.len() <= MAX_NAME_BYTES
    });
    parts_fine
        && path.len() <= MAX_PATH_BYTES
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
}

fn check_names(files: &[PackageFile], package: &mut Package<'_>) {
    let mut seen = BTreeSet::new();
    for file in files {
        check_name(package, &mut seen, &file.path);
    }
}

fn check_name(package: &mut Package<'_>, seen: &mut BTreeSet<String>, path: &str) {
    if !safe_name(path) {
        package.report((Check::Name, path), "an unsafe file name");
    }
    if !seen.insert(path.to_lowercase()) {
        package.report((Check::Name, path), "repeats another name, ignoring case");
    }
}

/// Whether `path` ends in one of `extensions`, ignoring case.
pub(crate) fn has_extension(path: &str, extensions: &[&str]) -> bool {
    let extension = std::path::Path::new(path).extension();
    extension.is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn is_xml_path(path: &str) -> bool {
    has_extension(path, &["xml", "xhtml", "opf", "ncx"])
}

fn read_documents<'a>(files: &'a [PackageFile], package: &mut Package<'a>) {
    for file in files.iter().filter(|f| is_xml_path(&f.path)) {
        read_document(package, file);
    }
}

fn read_document<'a>(package: &mut Package<'a>, file: &'a PackageFile) {
    let parsed = std::str::from_utf8(&file.bytes)
        .map_err(|_| "not UTF-8".to_owned())
        .and_then(|text| parse(text).map_err(|error| error.to_string()));
    match parsed {
        Ok(items) => drop(package.docs.insert(file.path.as_str(), items)),
        Err(detail) => package.report((Check::WellFormed, &file.path), detail),
    }
}

pub(crate) fn attribute<'a>(attributes: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// One manifest entry.
struct Entry {
    id: String,
    href: String,
    media_type: String,
    properties: String,
}

/// The package document as the audit reads it.
struct Opf {
    dir: String,
    manifest: Vec<Entry>,
    spine: Vec<String>,
    toc: Option<String>,
}

fn entry_of(attributes: &[(String, String)]) -> Entry {
    let get = |name| attribute(attributes, name).unwrap_or_default().to_owned();
    Entry {
        id: get("id"),
        href: get("href"),
        media_type: get("media-type"),
        properties: get("properties"),
    }
}

fn read_opf(path: &str, items: &[Item]) -> Opf {
    let mut opf = Opf {
        dir: path.rsplit_once('/').map_or("", |(dir, _)| dir).to_owned(),
        manifest: Vec::new(),
        spine: Vec::new(),
        toc: None,
    };
    for item in items {
        read_opf_item(&mut opf, item);
    }
    opf
}

fn read_opf_item(opf: &mut Opf, item: &Item) {
    let Item::Start { name, attributes } = item else {
        return;
    };
    match name.as_str() {
        "item" => opf.manifest.push(entry_of(attributes)),
        "itemref" => opf
            .spine
            .extend(attribute(attributes, "idref").map(str::to_owned)),
        "spine" => opf.toc = attribute(attributes, "toc").map(str::to_owned),
        _ => {}
    }
}

/// The path of `reference` seen from the directory `dir`, or `None` when it leaves the package.
pub(crate) fn join(dir: &str, reference: &str) -> Option<String> {
    let start: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    let parts = reference.split('/').try_fold(start, step)?;
    Some(parts.join("/"))
}

fn step<'a>(mut parts: Vec<&'a str>, part: &'a str) -> Option<Vec<&'a str>> {
    if part.is_empty() || part == "." {
        Some(parts)
    } else if part == ".." {
        parts.pop().map(|_| parts)
    } else {
        parts.push(part);
        Some(parts)
    }
}

fn rootfile(item: &Item) -> Option<String> {
    let Item::Start { name, attributes } = item else {
        return None;
    };
    attribute(attributes, "full-path")
        .filter(|_| name == "rootfile")
        .map(str::to_owned)
}

/// The package document named by the container, when it exists and parsed.
fn container_target(package: &mut Package<'_>) -> Option<String> {
    let path = "META-INF/container.xml";
    let target = package
        .docs
        .get(path)
        .and_then(|items| items.iter().find_map(rootfile));
    let found = target.filter(|t| package.files.contains_key(t.as_str()));
    if found.is_none() {
        package.report(
            (Check::Container, path),
            "names no package document that exists",
        );
    }
    found
}

fn check_package(package: &mut Package<'_>, navigation: &Navigation) {
    let Some(path) = container_target(package) else {
        return;
    };
    let Some(items) = package.docs.get(path.as_str()) else {
        return;
    };
    let opf = read_opf(&path, items);
    check_manifest(package, (&path, &opf));
    check_spine(package, (&path, &opf), navigation);
}

fn check_manifest(package: &mut Package<'_>, (path, opf): (&str, &Opf)) {
    let mut ids = BTreeSet::new();
    let mut listed = BTreeSet::new();
    for entry in &opf.manifest {
        listed.extend(check_entry(package, (path, opf), (entry, &mut ids)));
    }
    let orphans: Vec<String> = package
        .files
        .keys()
        .filter(|f| **f != path && **f != "META-INF/container.xml" && **f != "mimetype")
        .filter(|f| !listed.contains(**f))
        .map(|f| (*f).to_owned())
        .collect();
    for orphan in orphans {
        package.report(
            (Check::Manifest, &orphan),
            "is in the package but not in the manifest",
        );
    }
    check_nav_property(package, (path, opf));
}

/// One manifest entry: its id is new and its file exists; returns the file's path.
fn check_entry<'e>(
    package: &mut Package<'_>,
    (path, opf): (&str, &Opf),
    (entry, ids): (&'e Entry, &mut BTreeSet<&'e str>),
) -> Option<String> {
    if !ids.insert(entry.id.as_str()) {
        package.report(
            (Check::Manifest, path),
            format!("id `{}` is used twice", entry.id),
        );
    }
    let target = join(&opf.dir, &entry.href);
    let exists = target
        .as_deref()
        .is_some_and(|t| package.files.contains_key(t));
    if !exists {
        package.report(
            (Check::Manifest, path),
            format!("`{}` names no file", entry.href),
        );
    }
    target
}

fn check_nav_property(package: &mut Package<'_>, (path, opf): (&str, &Opf)) {
    let navs = opf
        .manifest
        .iter()
        .filter(|e| e.properties.split_whitespace().any(|p| p == "nav"))
        .count();
    if navs != 1 {
        package.report(
            (Check::Manifest, path),
            format!("{navs} items have the `nav` property"),
        );
    }
    let ncx = opf
        .toc
        .as_deref()
        .and_then(|id| opf.manifest.iter().find(|e| e.id == id));
    if ncx.is_none_or(|e| e.media_type != "application/x-dtbncx+xml") {
        package.report((Check::Manifest, path), "the spine names no NCX");
    }
}

fn check_spine(package: &mut Package<'_>, (path, opf): (&str, &Opf), navigation: &Navigation) {
    for idref in &opf.spine {
        check_itemref(package, (path, opf), idref);
    }
    let found: Vec<&str> = opf
        .spine
        .iter()
        .filter(|i| i.starts_with("s-"))
        .map(String::as_str)
        .collect();
    let wanted: Vec<String> = navigation
        .pages()
        .iter()
        .map(|id| format!("s-{id}"))
        .collect();
    if found != wanted.iter().map(String::as_str).collect::<Vec<_>>() {
        package.report(
            (Check::Spine, path),
            "the section pages are not the tree's pages in order",
        );
    }
}

fn check_itemref(package: &mut Package<'_>, (path, opf): (&str, &Opf), idref: &str) {
    let entry = opf.manifest.iter().find(|e| e.id == idref);
    if entry.is_none_or(|e| e.media_type != "application/xhtml+xml") {
        package.report(
            (Check::Spine, path),
            format!("`{idref}` is not an XHTML manifest item"),
        );
    }
}

/// The nesting of the navigation document: `ol` elements inside the `toc` nav.
struct NavWalk<'a> {
    stack: Vec<&'a str>,
    toc_at: Option<usize>,
    found: Vec<(usize, String)>,
}

/// `(depth, href)` of every link of the navigation document's `toc` list.
fn nav_links(items: &[Item]) -> Vec<(usize, String)> {
    let mut walk = NavWalk {
        stack: Vec::new(),
        toc_at: None,
        found: Vec::new(),
    };
    for item in items {
        nav_item(&mut walk, item);
    }
    walk.found
}

fn nav_item<'a>(walk: &mut NavWalk<'a>, item: &'a Item) {
    match item {
        Item::Start { name, attributes } => nav_start(walk, (name, attributes)),
        Item::End => nav_end(walk),
        Item::Text(_) => {}
    }
}

fn nav_start<'a>(walk: &mut NavWalk<'a>, (name, attributes): (&'a str, &[(String, String)])) {
    walk.stack.push(name);
    let is_toc = name == "nav" && attribute(attributes, "epub:type") == Some("toc");
    walk.toc_at = walk.toc_at.or(is_toc.then_some(walk.stack.len()));
    let depth = walk
        .toc_at
        .map(|at| walk.stack.iter().skip(at).filter(|n| **n == "ol").count());
    let href = attribute(attributes, "href").filter(|_| name == "a");
    walk.found
        .extend(depth.zip(href).map(|(d, h)| (d, h.to_owned())));
}

fn nav_end(walk: &mut NavWalk<'_>) {
    walk.stack.pop();
    walk.toc_at = walk.toc_at.filter(|at| *at <= walk.stack.len());
}

/// `(depth, src)` of every `content` of the NCX, depth by nested `navPoint`.
fn ncx_links(items: &[Item]) -> Vec<(usize, String)> {
    let mut stack: Vec<&str> = Vec::new();
    let mut found = Vec::new();
    for item in items {
        found.extend(ncx_item(&mut stack, item));
    }
    found
}

fn ncx_item<'a>(stack: &mut Vec<&'a str>, item: &'a Item) -> Option<(usize, String)> {
    match item {
        Item::Start { name, attributes } => {
            stack.push(name);
            let depth = stack.iter().filter(|n| **n == "navPoint").count();
            attribute(attributes, "src")
                .filter(|_| name == "content")
                .map(|src| (depth, src.to_owned()))
        }
        Item::End => {
            stack.pop();
            None
        }
        Item::Text(_) => None,
    }
}

fn check_navigation(package: &mut Package<'_>, navigation: &Navigation) {
    let nav = package
        .docs
        .get("OEBPS/nav.xhtml")
        .map(|items| nav_links(items));
    let ncx = package
        .docs
        .get("OEBPS/toc.ncx")
        .map(|items| ncx_links(items));
    let expected: Vec<(usize, String)> = clamped(navigation.nav())
        .into_iter()
        .zip(navigation.nav())
        .map(|(depth, item)| (depth, page_href(item.target)))
        .collect();
    if nav.as_ref().is_some_and(|found| *found != expected) {
        let detail = "the entries are not the tree's navigation";
        package.report((Check::Nav, "OEBPS/nav.xhtml"), detail);
    }
    if nav.zip(ncx).is_some_and(|(nav, ncx)| nav != ncx) {
        let detail = "the entries are not those of the navigation document";
        package.report((Check::Ncx, "OEBPS/toc.ncx"), detail);
    }
    check_contents_page(package, navigation);
}

fn check_contents_page(package: &mut Package<'_>, navigation: &Navigation) {
    let path = "OEBPS/text/contents.xhtml";
    let Some(items) = package.docs.get(path) else {
        return;
    };
    let found: Vec<String> = nav_links(items).into_iter().map(|(_, href)| href).collect();
    let expected: Vec<String> = navigation
        .contents_page()
        .iter()
        .map(|item| page_file(item.target))
        .collect();
    if found != expected {
        package.report(
            (Check::Contents, path),
            "the entries are not the tree's body entries",
        );
    }
}

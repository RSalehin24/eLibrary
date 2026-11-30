//! The curated document (domain model section 5): the one authoritative copy of what curation
//! decided, as deterministic JSON. The same inputs give the same bytes and so the same hash;
//! the EPUB, preview and cover are derived from it.

use domain_classify::Hints;
use domain_compose::{BookFacts, Composed, Validation};
use domain_document::{Block, BlockKind, Node};
use domain_entities::Found;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Document format version.
pub const VERSION: u64 = 1;
/// Deepest nesting written; the tree validators cap the depth at 6, so this is a backstop.
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CuratedError {
    #[error("the section tree is deeper than {MAX_DEPTH}")]
    TooDeep,
    #[error("the document could not be written as JSON")]
    Serialize,
}

/// A written document and its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Curated {
    pub bytes: Vec<u8>,
    /// SHA-256 of `bytes`, lower-case hex.
    pub hash: String,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn ids<'a>(blocks: impl IntoIterator<Item = &'a domain_document::BlockId>) -> Vec<String> {
    blocks.into_iter().map(ToString::to_string).collect()
}

fn node(node: &Node, depth: usize) -> Result<Value, CuratedError> {
    if depth > MAX_DEPTH {
        return Err(CuratedError::TooDeep);
    }
    let children: Result<Vec<Value>, CuratedError> = node
        .children
        .iter()
        .map(|c| self::node(c, depth + 1))
        .collect();
    let source = match &node.source {
        domain_document::SourceRef::Toc { path } => json!({ "toc": path }),
        domain_document::SourceRef::Inferred { boundary_hash } => {
            json!({ "inferred": boundary_hash })
        }
    };
    Ok(json!({
        "id": node.id.to_string(),
        "title": node.title.as_str(),
        "kind": format!("{:?}", node.kind),
        "source": source,
        "empty_at_source": node.empty.is_some(),
        "blocks": ids(&node.own_blocks),
        "children": children?,
    }))
}

fn kind_of(kind: BlockKind) -> (String, Option<u8>) {
    match kind {
        BlockKind::Heading { level } => ("heading".to_owned(), Some(level.get())),
        BlockKind::ListItem { depth } => ("list_item".to_owned(), Some(depth)),
        BlockKind::Paragraph => ("paragraph".to_owned(), None),
        BlockKind::Quote => ("quote".to_owned(), None),
        BlockKind::Image => ("image".to_owned(), None),
        BlockKind::Separator => ("separator".to_owned(), None),
        BlockKind::TableRow => ("table_row".to_owned(), None),
        BlockKind::Verse => ("verse".to_owned(), None),
    }
}

fn block(block: &Block) -> Value {
    let (kind, level) = kind_of(block.kind);
    json!({
        "id": block.id.to_string(),
        "kind": kind,
        "level": level,
        "text": block.text.as_str(),
        "html": block.html.as_str(),
        "page": block.origin.page.url_key,
        "page_sha256": block.origin.page.sha256,
        "dom_path": block.origin.dom_path,
        "ordinal": block.origin.ordinal,
    })
}

fn evidence<T>(found: &Found<T>) -> Value {
    json!({
        "blocks": ids(&found.evidence.block_ids),
        "rule": found.evidence.rule_id,
        "confidence": found.evidence.confidence.get(),
    })
}

fn credits(facts: &BookFacts) -> Vec<Value> {
    let name = |t: &domain_text::DisplayText| t.as_str().to_owned();
    let one = |c: &Found<domain_entities::Credit>| {
        json!({
            "role": format!("{:?}", c.value.role),
            "name": c.value.person.name.as_str(),
            "honorific": c.value.person.honorific.as_ref().map(name),
            "verdict": format!("{:?}", c.value.person.verdict),
            "evidence": evidence(c),
        })
    };
    facts.credits.iter().map(one).collect()
}

fn publishers(facts: &BookFacts) -> Vec<Value> {
    let text = |t: &domain_text::DisplayText| t.as_str().to_owned();
    let one = |p: &Found<domain_entities::Org>| {
        json!({
            "name": p.value.name.as_str(),
            "address": p.value.address.as_ref().map(text),
            "verdict": format!("{:?}", p.value.verdict),
            "evidence": evidence(p),
        })
    };
    facts.publishers.iter().map(one).collect()
}

fn facts(facts: &BookFacts) -> Value {
    let editions = facts.editions.iter().map(|e| {
        json!({ "label": e.value.label.as_str(), "number": e.value.number, "evidence": evidence(e) })
    });
    let dates = facts
        .first_published
        .iter()
        .map(|d| json!({ "year": d.value.year, "month": d.value.month, "evidence": evidence(d) }));
    let originals = facts
        .original_titles
        .iter()
        .map(|t| json!({ "title": t.value.as_str(), "evidence": evidence(t) }));
    json!({
        "credits": credits(facts),
        "publishers": publishers(facts),
        "editions": editions.collect::<Vec<Value>>(),
        "first_published": dates.collect::<Vec<Value>>(),
        "original_titles": originals.collect::<Vec<Value>>(),
        "unlabelled": ids(&facts.unlabelled),
    })
}

fn front(composed: &Composed) -> Vec<Value> {
    composed
        .tree
        .front
        .iter()
        .map(|slot| {
            json!({
                "id": slot.id.to_string(),
                "kind": format!("{:?}", slot.kind),
                "title": slot.title.as_ref().map(domain_text::DisplayText::as_str),
                "blocks": ids(&slot.blocks),
            })
        })
        .collect()
}

fn validation(validation: &Validation) -> Value {
    let findings: Vec<Value> = validation
        .findings
        .iter()
        .map(|f| json!({ "code": f.code, "review": format!("{:?}", f.review), "subject": f.subject }))
        .collect();
    json!({ "status": format!("{:?}", validation.status), "findings": findings })
}

/// The title and author the source gave (`null` when it gave none).
fn hints_json(hints: &Hints) -> Value {
    json!({
        "title": hints.title.as_ref().map(domain_text::DisplayText::as_str),
        "author": hints.author.as_ref().map(domain_text::DisplayText::as_str),
    })
}

fn completeness(c: &domain_compose::Completeness) -> Value {
    json!({
        "expected": c.expected,
        "fetched": c.fetched,
        "empty_at_source": c.empty_at_source,
        "missing": c.missing,
    })
}

/// Writes the curated document of a composed book.
///
/// # Errors
/// [`CuratedError::TooDeep`] when the tree is deeper than the writer allows.
pub fn write(
    composed: &Composed,
    (facts_of, verdict, hints): (&BookFacts, &Validation, &Hints),
    ruleset_hash: &str,
) -> Result<Curated, CuratedError> {
    let body: Result<Vec<Value>, CuratedError> =
        composed.tree.body.iter().map(|n| node(n, 1)).collect();
    let back: Result<Vec<Value>, CuratedError> =
        composed.tree.back.iter().map(|n| node(n, 1)).collect();
    let order = composed.tree.reading_order();
    let blocks: Vec<Value> = order
        .iter()
        .filter_map(|id| composed.blocks.get(id))
        .map(block)
        .collect();
    let c = &composed.completeness;
    let document = json!({
        "version": VERSION,
        "ruleset_hash": ruleset_hash,
        "toc": format!("{:?}", composed.tree.toc),
        "hints": hints_json(hints),
        "front": front(composed),
        "body": body?,
        "back": back?,
        "blocks": blocks,
        "facts": facts(facts_of),
        "completeness": completeness(c),
        "validation": validation(verdict),
    });
    let bytes = serde_json::to_vec(&document).map_err(|_| CuratedError::Serialize)?;
    let hash = hex(&Sha256::digest(&bytes));
    Ok(Curated { bytes, hash })
}

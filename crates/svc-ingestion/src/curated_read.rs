//! Reads a curated document back (domain model section 5): the tree and the blocks the EPUB
//! builder needs. Strict like the manifest reader: a wrong type, a missing field, an unknown
//! kind or a block named by the tree but absent from the document is an error naming it, so a
//! document written by another version never half-loads. Each block's markup is sanitized again
//! on the way in (the inline profile is idempotent), so a tampered file cannot carry script into
//! a package.

use std::collections::BTreeSet;
use std::str::FromStr;

use contracts_ids::SectionId;
use domain_document::{
    Block, BlockId, BlockKind, EmptyReason, FrontKind, FrontSlot, HeadingLevel, Marks, Node,
    Origin, PageRef, SectionKind, SectionTree, SourceRef, TocPolicy,
};
use domain_html::{Profile, sanitize};
use domain_text::DisplayText;
use serde_json::Value;

use crate::curated::VERSION;

/// Largest document read (my limit, not in the limits table).
pub const MAX_BYTES: usize = 128 * 1024 * 1024;
/// Most nodes and most blocks a document may hold.
pub const MAX_ITEMS: usize = 200_000;
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error("the document is larger than {MAX_BYTES} bytes")]
    TooLarge,
    #[error("the document is not valid JSON")]
    NotJson,
    #[error("the document version is not {VERSION}")]
    Version,
    #[error("field `{0}` is missing or has the wrong type")]
    Field(&'static str),
    #[error("`{value}` is not a known {kind}")]
    Unknown { kind: &'static str, value: String },
    #[error("the document holds more than {MAX_ITEMS} nodes or blocks")]
    TooMany,
    #[error("the tree is deeper than {MAX_DEPTH}")]
    TooDeep,
    #[error("block `{0}` is named by the tree but not in the document")]
    MissingBlock(String),
    #[error("the markup of block `{0}` cannot be accepted")]
    Html(String),
}

/// The role of a credit the builder writes into the package document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreditRole {
    Writer,
    Translator,
    Editor,
    Compiler,
}

/// A person the document is sure of (`Person` verdict) with the role it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit {
    pub role: CreditRole,
    pub name: DisplayText,
}

/// What the builder takes from a curated document.
#[derive(Debug, Clone)]
pub struct Document {
    pub ruleset_hash: String,
    /// The title and author the source gave.
    pub title: Option<DisplayText>,
    pub author: Option<DisplayText>,
    /// Credits the document is sure of, in the order found; doubtful ones and adaptations are
    /// left out (the package format has no role for them).
    pub credits: Vec<Credit>,
    /// The first publisher whose name holds a publisher word.
    pub publisher: Option<DisplayText>,
    /// `YYYY` or `YYYY-MM`, the first publication date found.
    pub date: Option<String>,
    pub tree: SectionTree,
    /// In reading order, each once.
    pub blocks: Vec<Block>,
}

type Object = serde_json::Map<String, Value>;

fn object<'a>(value: &'a Value, name: &'static str) -> Result<&'a Object, ReadError> {
    value.as_object().ok_or(ReadError::Field(name))
}

fn text<'a>(from: &'a Object, name: &'static str) -> Result<&'a str, ReadError> {
    from.get(name)
        .and_then(Value::as_str)
        .ok_or(ReadError::Field(name))
}

fn list<'a>(from: &'a Object, name: &'static str) -> Result<&'a [Value], ReadError> {
    from.get(name)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or(ReadError::Field(name))
}

/// A text, or `None` for `null`; any other type is an error.
fn optional_text(from: &Object, name: &'static str) -> Result<Option<DisplayText>, ReadError> {
    match from.get(name) {
        Some(Value::String(text)) => Ok(Some(DisplayText::new(text))),
        Some(Value::Null) => Ok(None),
        _ => Err(ReadError::Field(name)),
    }
}

fn unknown<T>(kind: &'static str, value: &str) -> Result<T, ReadError> {
    Err(ReadError::Unknown {
        kind,
        value: value.to_owned(),
    })
}

fn section_id(from: &Object, name: &'static str) -> Result<SectionId, ReadError> {
    SectionId::from_str(text(from, name)?).map_err(|_| ReadError::Field(name))
}

fn block_ids(from: &Object, name: &'static str) -> Result<Vec<BlockId>, ReadError> {
    list(from, name)?
        .iter()
        .map(|v| {
            v.as_str()
                .and_then(BlockId::from_hex)
                .ok_or(ReadError::Field(name))
        })
        .collect()
}

fn section_kind(name: &str) -> Result<SectionKind, ReadError> {
    match name {
        "Part" => Ok(SectionKind::Part),
        "Chapter" => Ok(SectionKind::Chapter),
        "Section" => Ok(SectionKind::Section),
        other => unknown("section kind", other),
    }
}

fn front_kind(name: &str) -> Result<FrontKind, ReadError> {
    match name {
        "Dedication" => Ok(FrontKind::Dedication),
        "BookInfo" => Ok(FrontKind::BookInfo),
        "Named" => Ok(FrontKind::Named),
        "Unnamed" => Ok(FrontKind::Unnamed),
        other => unknown("front kind", other),
    }
}

fn source_ref(value: Option<&Value>) -> Result<SourceRef, ReadError> {
    let from = object(value.ok_or(ReadError::Field("source"))?, "source")?;
    match (from.get("toc"), from.get("inferred")) {
        (Some(Value::String(path)), None) => Ok(SourceRef::Toc { path: path.clone() }),
        (None, Some(Value::String(hash))) => Ok(SourceRef::Inferred {
            boundary_hash: hash.clone(),
        }),
        _ => Err(ReadError::Field("source")),
    }
}

/// A node and its children; `count` is the nodes read so far.
fn node(value: &Value, (depth, count): (usize, &mut usize)) -> Result<Node, ReadError> {
    if depth > MAX_DEPTH {
        return Err(ReadError::TooDeep);
    }
    *count += 1;
    let from = object(value, "node")?;
    let children = list(from, "children")?
        .iter()
        .map(|child| node(child, (depth + 1, &mut *count)))
        .collect::<Result<_, _>>()?;
    let empty = from.get("empty_at_source").and_then(Value::as_bool);
    Ok(Node {
        id: section_id(from, "id")?,
        title: DisplayText::new(text(from, "title")?),
        kind: section_kind(text(from, "kind")?)?,
        children,
        own_blocks: block_ids(from, "blocks")?,
        source: source_ref(from.get("source"))?,
        evidence: Vec::new(),
        empty: empty
            .ok_or(ReadError::Field("empty_at_source"))?
            .then_some(EmptyReason::EmptyAtSource),
    })
}

fn nodes(from: &Object, name: &'static str, count: &mut usize) -> Result<Vec<Node>, ReadError> {
    list(from, name)?
        .iter()
        .map(|value| node(value, (1, &mut *count)))
        .collect()
}

fn front_slot(value: &Value) -> Result<FrontSlot, ReadError> {
    let from = object(value, "front")?;
    let title = match from.get("title") {
        Some(Value::String(title)) => Some(DisplayText::new(title)),
        Some(Value::Null) => None,
        _ => return Err(ReadError::Field("title")),
    };
    Ok(FrontSlot {
        id: section_id(from, "id")?,
        kind: front_kind(text(from, "kind")?)?,
        title,
        blocks: block_ids(from, "blocks")?,
    })
}

fn toc_policy(name: &str) -> Result<TocPolicy, ReadError> {
    match name {
        "FromTree" => Ok(TocPolicy::FromTree),
        "Omit" => Ok(TocPolicy::Omit),
        other => unknown("contents policy", other),
    }
}

fn block_kind(from: &Object) -> Result<BlockKind, ReadError> {
    let level = from.get("level").and_then(Value::as_u64);
    let small = |name| {
        level
            .and_then(|l| u8::try_from(l).ok())
            .ok_or(ReadError::Field(name))
    };
    match text(from, "kind")? {
        "heading" => HeadingLevel::new(small("level")?)
            .map(|level| BlockKind::Heading { level })
            .ok_or(ReadError::Field("level")),
        "list_item" => Ok(BlockKind::ListItem {
            depth: small("level")?,
        }),
        "paragraph" => Ok(BlockKind::Paragraph),
        "quote" => Ok(BlockKind::Quote),
        "image" => Ok(BlockKind::Image),
        "separator" => Ok(BlockKind::Separator),
        "table_row" => Ok(BlockKind::TableRow),
        "verse" => Ok(BlockKind::Verse),
        other => unknown("block kind", other),
    }
}

fn block(value: &Value) -> Result<Block, ReadError> {
    let from = object(value, "block")?;
    let id_text = text(from, "id")?;
    let id = BlockId::from_hex(id_text).ok_or(ReadError::Field("id"))?;
    let html = sanitize(Profile::Inline, text(from, "html")?)
        .map_err(|_| ReadError::Html(id_text.to_owned()))?;
    let ordinal = from
        .get("ordinal")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(ReadError::Field("ordinal"))?;
    Ok(Block {
        id,
        kind: block_kind(from)?,
        text: DisplayText::new(text(from, "text")?),
        html,
        marks: Marks::default(),
        origin: Origin {
            page: PageRef {
                url_key: text(from, "page")?.to_owned(),
                sha256: text(from, "page_sha256")?.to_owned(),
            },
            dom_path: text(from, "dom_path")?.to_owned(),
            ordinal,
        },
    })
}

/// Every block the tree names must be in the document.
fn check_placed(tree: &SectionTree, blocks: &[Block]) -> Result<(), ReadError> {
    let held: BTreeSet<BlockId> = blocks.iter().map(|b| b.id).collect();
    let named = tree.front.iter().flat_map(|slot| slot.blocks.iter()).chain(
        tree.nodes()
            .into_iter()
            .flat_map(|(_, n)| n.own_blocks.iter()),
    );
    let absent = named.into_iter().find(|id| !held.contains(id));
    match absent {
        Some(id) => Err(ReadError::MissingBlock(id.to_string())),
        None => Ok(()),
    }
}

fn role_of(name: &str) -> Option<CreditRole> {
    match name {
        "Writer" => Some(CreditRole::Writer),
        "Translator" => Some(CreditRole::Translator),
        "Editor" => Some(CreditRole::Editor),
        "Compiler" => Some(CreditRole::Compiler),
        _ => None,
    }
}

/// One credit, when its verdict is `Person` and its role is one the package has.
fn credit_of(value: &Value) -> Result<Option<Credit>, ReadError> {
    let from = object(value, "credits")?;
    let name = text(from, "name")?;
    let sure = text(from, "verdict")? == "Person";
    let role = role_of(text(from, "role")?).filter(|_| sure);
    Ok(role.map(|role| Credit {
        role,
        name: DisplayText::new(name),
    }))
}

/// The credits whose verdict is `Person` and whose role the package has.
fn credits_of(facts: &Object) -> Result<Vec<Credit>, ReadError> {
    let all: Vec<Option<Credit>> = list(facts, "credits")?
        .iter()
        .map(credit_of)
        .collect::<Result<_, _>>()?;
    Ok(all.into_iter().flatten().collect())
}

/// The name of a publisher entry when its verdict is `Publisher`.
fn publisher_name(value: &Value) -> Result<Option<DisplayText>, ReadError> {
    let from = object(value, "publishers")?;
    let name = text(from, "name")?;
    let sure = text(from, "verdict")? == "Publisher";
    Ok(sure.then(|| DisplayText::new(name)))
}

fn publisher_of(facts: &Object) -> Result<Option<DisplayText>, ReadError> {
    let all: Vec<Option<DisplayText>> = list(facts, "publishers")?
        .iter()
        .map(publisher_name)
        .collect::<Result<_, _>>()?;
    Ok(all.into_iter().flatten().next())
}

fn date_of(facts: &Object) -> Result<Option<String>, ReadError> {
    let Some(first) = list(facts, "first_published")?.first() else {
        return Ok(None);
    };
    let from = object(first, "first_published")?;
    let year = from
        .get("year")
        .and_then(Value::as_u64)
        .ok_or(ReadError::Field("year"))?;
    Ok(Some(match from.get("month").and_then(Value::as_u64) {
        Some(month) => format!("{year:04}-{month:02}"),
        None => format!("{year:04}"),
    }))
}

fn tree_of(root: &Object, count: &mut usize) -> Result<SectionTree, ReadError> {
    Ok(SectionTree {
        front: list(root, "front")?
            .iter()
            .map(front_slot)
            .collect::<Result<_, _>>()?,
        toc: toc_policy(text(root, "toc")?)?,
        body: nodes(root, "body", count)?,
        back: nodes(root, "back", count)?,
    })
}

/// Reads the document.
///
/// # Errors
/// [`ReadError`] for a document that is too large, not JSON, of another version, with a missing
/// or mistyped field, an unknown kind, a tree that is too deep or names a block it does not hold,
/// or markup that cannot be accepted.
pub fn read(bytes: &[u8]) -> Result<Document, ReadError> {
    if bytes.len() > MAX_BYTES {
        return Err(ReadError::TooLarge);
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ReadError::NotJson)?;
    let root = object(&value, "document")?;
    if root.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return Err(ReadError::Version);
    }
    let mut count = 0;
    let tree = tree_of(root, &mut count)?;
    let blocks: Vec<Block> = list(root, "blocks")?
        .iter()
        .map(block)
        .collect::<Result<_, _>>()?;
    if count + blocks.len() > MAX_ITEMS {
        return Err(ReadError::TooMany);
    }
    check_placed(&tree, &blocks)?;
    let facts = object(root.get("facts").ok_or(ReadError::Field("facts"))?, "facts")?;
    let hints = object(root.get("hints").ok_or(ReadError::Field("hints"))?, "hints")?;
    Ok(Document {
        ruleset_hash: text(root, "ruleset_hash")?.to_owned(),
        title: optional_text(hints, "title")?,
        author: optional_text(hints, "author")?,
        credits: credits_of(facts)?,
        publisher: publisher_of(facts)?,
        date: date_of(facts)?,
        tree,
        blocks,
    })
}

//! Blocks from a parsed page (block-ir README, "Parsing rules" 2 to 9): the main content
//! container is found by the adapter's class, everything else becomes recorded chrome; block
//! elements become blocks, other containers are unwrapped, and loose text between blocks becomes
//! a paragraph of its own so nothing is lost silently.

use std::rc::Rc;

use domain_document::{
    Block, BlockId, BlockKind, ChromeBlock, ChromeReason, HeadingLevel, Origin, Page, PageRef,
};
use domain_text::DisplayText;

use crate::inline::{Inline, read_inline};
use crate::{Dom, Node};

/// Most blocks (content and chrome) one page may hold.
pub const MAX_BLOCKS: usize = 100_000;

/// What the adapter knows about the source site.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractRules {
    /// The class of the main content container; the page body when `None` or not found.
    pub content_class: Option<String>,
    /// Classes whose blocks are page furniture even inside the content container.
    pub chrome_classes: Vec<(String, ChromeReason)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractError {
    TooManyBlocks,
    /// One block's inline markup is larger than the profile allows.
    BlockTooLarge,
}

const HEADINGS: [&str; 6] = ["h1", "h2", "h3", "h4", "h5", "h6"];
const LEAF_BLOCKS: [&str; 6] = ["p", "pre", "hr", "tr", "img", "blockquote"];
const CONTAINERS: [&str; 30] = [
    "html",
    "body",
    "div",
    "section",
    "article",
    "main",
    "ul",
    "ol",
    "table",
    "tbody",
    "thead",
    "tfoot",
    "td",
    "th",
    "figure",
    "figcaption",
    "header",
    "footer",
    "nav",
    "aside",
    "dl",
    "dt",
    "dd",
    "form",
    "details",
    "summary",
    "address",
    "center",
    "li",
    "hgroup",
];
const NOT_CONTENT: [&str; 6] = ["script", "style", "template", "noscript", "head", "title"];
const SEPARATOR_CHARS: [char; 10] = ['.', '।', '*', '·', '•', '-', '—', '~', '॥', ' '];

#[derive(Clone)]
struct Ctx {
    in_content: bool,
    chrome: Option<ChromeReason>,
    list_depth: u8,
}

/// Work still to do, in document order.
enum Item {
    Element {
        node: Rc<Node>,
        path: String,
        ctx: Ctx,
    },
    /// Loose inline content of an unwrapped container.
    Run {
        nodes: Vec<Rc<Node>>,
        path: String,
        ctx: Ctx,
    },
}

/// What one block is made from.
struct Piece<'a> {
    name: &'a str,
    children: &'a [Rc<Node>],
    element: Option<&'a Node>,
    path: String,
}

struct Out<'a> {
    page: &'a PageRef,
    rules: &'a ExtractRules,
    root: Rc<Node>,
    blocks: Vec<Block>,
    chrome: Vec<ChromeBlock>,
    ordinal: u32,
}

impl Out<'_> {
    fn origin(&mut self, dom_path: String) -> Result<Origin, ExtractError> {
        let ordinal = self.ordinal;
        self.ordinal = ordinal.saturating_add(1);
        (self.blocks.len() + self.chrome.len() < MAX_BLOCKS)
            .then(|| Origin {
                page: self.page.clone(),
                dom_path,
                ordinal,
            })
            .ok_or(ExtractError::TooManyBlocks)
    }
}

fn classes(node: &Node) -> Vec<String> {
    node.attr("class").map_or_else(Vec::new, |c| {
        c.split_whitespace().map(str::to_owned).collect()
    })
}

fn has_class(node: &Node, wanted: &str) -> bool {
    classes(node).iter().any(|c| c == wanted)
}

fn heading_level(name: &str) -> Option<HeadingLevel> {
    HEADINGS
        .iter()
        .position(|h| *h == name)
        .and_then(|at| u8::try_from(at + 1).ok())
        .and_then(HeadingLevel::new)
}

/// The container of the main content: the adapter's class, else the body, else the document.
fn content_root(dom: &Dom, rules: &ExtractRules) -> Option<Rc<Node>> {
    let items = dom.walk();
    let by_class = rules.content_class.as_deref().and_then(|class| {
        items
            .iter()
            .find(|i| i.node.html_name().is_some() && has_class(&i.node, class))
    });
    by_class
        .or_else(|| {
            items
                .iter()
                .find(|i| i.node.html_name().as_deref() == Some("body"))
        })
        .map(|i| Rc::clone(&i.node))
}

fn is_structural(name: &str) -> bool {
    heading_level(name).is_some() || LEAF_BLOCKS.contains(&name) || CONTAINERS.contains(&name)
}

fn has_structural_child(node: &Node) -> bool {
    node.children()
        .iter()
        .any(|c| c.html_name().is_some_and(|x| is_structural(&x)))
}

fn is_block_element(node: &Node, name: &str) -> bool {
    heading_level(name).is_some()
        || LEAF_BLOCKS.contains(&name)
        || (name == "li" && !has_structural_child(node))
}

fn child_ctx(out: &Out<'_>, (node, name): (&Rc<Node>, &str), ctx: &Ctx) -> Ctx {
    let by_class = out
        .rules
        .chrome_classes
        .iter()
        .find(|(class, _)| has_class(node, class))
        .map(|(_, reason)| *reason);
    let by_tag = match name {
        "nav" => Some(ChromeReason::Navigation),
        "footer" => Some(ChromeReason::Footer),
        _ => None,
    };
    Ctx {
        in_content: ctx.in_content || Rc::ptr_eq(node, &out.root),
        chrome: ctx.chrome.or(by_class).or(by_tag),
        list_depth: ctx.list_depth + u8::from(name == "ul" || name == "ol"),
    }
}

fn is_separator_text(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 12
        && trimmed.chars().all(|c| SEPARATOR_CHARS.contains(&c))
}

fn is_image_source_allowed(src: &str) -> bool {
    let lower = src.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:image/")
}

fn kind_of(piece: &Piece<'_>, inline: &Inline, ctx: &Ctx) -> BlockKind {
    let image_ok = piece
        .element
        .and_then(|e| e.attr("src"))
        .is_some_and(|s| is_image_source_allowed(&s));
    match piece.name {
        "hr" => BlockKind::Separator,
        "tr" => BlockKind::TableRow,
        "blockquote" => BlockKind::Quote,
        "li" => BlockKind::ListItem {
            depth: ctx.list_depth.saturating_sub(1),
        },
        "img" if image_ok => BlockKind::Image,
        "p" if is_separator_text(&inline.text) => BlockKind::Separator,
        other => {
            heading_level(other).map_or(BlockKind::Paragraph, |level| BlockKind::Heading { level })
        }
    }
}

/// The text of a block: an image's alternative text, otherwise its collapsed text.
fn text_of(piece: &Piece<'_>, inline: &Inline) -> String {
    let alt = piece
        .element
        .and_then(|e| e.attr("alt"))
        .unwrap_or_default();
    match piece.name {
        "img" => alt.split_whitespace().collect::<Vec<_>>().join(" "),
        _ => inline.text.clone(),
    }
}

/// Why a piece is not content, if it is not.
fn chrome_reason(ctx: &Ctx, (kind, text): (BlockKind, &str)) -> Option<ChromeReason> {
    let outside = (!ctx.in_content).then_some(ChromeReason::Navigation);
    let empty = text.is_empty() && !matches!(kind, BlockKind::Separator | BlockKind::Image);
    ctx.chrome
        .or(outside)
        .or_else(|| empty.then_some(ChromeReason::Empty))
}

/// Records one block, or the chrome it is.
fn emit(out: &mut Out<'_>, piece: Piece<'_>, ctx: &Ctx) -> Result<(), ExtractError> {
    let inline = read_inline(piece.children).map_err(|_| ExtractError::BlockTooLarge)?;
    let kind = kind_of(&piece, &inline, ctx);
    let text = text_of(&piece, &inline);
    let blocked_image = piece.name == "img" && kind != BlockKind::Image;
    let reason =
        chrome_reason(ctx, (kind, &text)).or_else(|| blocked_image.then_some(ChromeReason::Empty));
    let origin = out.origin(piece.path)?;
    record(out, reason, (origin, kind, &text, inline));
    Ok(())
}

fn record(
    out: &mut Out<'_>,
    reason: Option<ChromeReason>,
    (origin, kind, text, inline): (Origin, BlockKind, &str, Inline),
) {
    let chrome = reason.map(|reason| ChromeBlock {
        id: origin.block_id(),
        reason,
        origin: origin.clone(),
    });
    let mut block = Block::new(origin, kind, (DisplayText::new(text), inline.html));
    block.marks = inline.marks;
    match chrome {
        Some(chrome) => out.chrome.push(chrome),
        None => out.blocks.push(block),
    }
}

fn is_loose(node: &Rc<Node>) -> bool {
    match node.html_name() {
        Some(name) => !is_structural(&name) && !NOT_CONTENT.contains(&name.as_str()),
        None => node.text().is_some(),
    }
}

/// Splits an unwrapped container's children into elements and runs of loose inline content,
/// pushed so the first item is popped first.
fn push_children(stack: &mut Vec<Item>, node: &Rc<Node>, (path, ctx): (&str, &Ctx)) {
    let mut items: Vec<Item> = Vec::new();
    let mut run: Vec<Rc<Node>> = Vec::new();
    let children = node.children();
    let end = children.len();
    for (index, child) in children.into_iter().enumerate() {
        place_child((&mut items, &mut run), (index, child), (path, ctx));
    }
    flush_run(&mut items, std::mem::take(&mut run), (path, ctx, end));
    stack.extend(items.into_iter().rev());
}

/// A loose child joins the run; anything else ends the run and becomes an item itself.
fn place_child(
    (items, run): (&mut Vec<Item>, &mut Vec<Rc<Node>>),
    (index, child): (usize, Rc<Node>),
    (path, ctx): (&str, &Ctx),
) {
    if is_loose(&child) {
        run.push(child);
        return;
    }
    flush_run(items, std::mem::take(run), (path, ctx, index));
    let name = child.html_name().unwrap_or_default();
    items.push(Item::Element {
        path: format!("{path}>{name}[{index}]"),
        node: child,
        ctx: ctx.clone(),
    });
}

fn has_content(run: &[Rc<Node>]) -> bool {
    run.iter()
        .any(|n| n.html_name().is_some() || n.text().is_some_and(|t| !t.trim().is_empty()))
}

fn flush_run(items: &mut Vec<Item>, run: Vec<Rc<Node>>, (path, ctx, at): (&str, &Ctx, usize)) {
    let item = has_content(&run).then(|| Item::Run {
        nodes: run,
        path: format!("{path}>#text[{at}]"),
        ctx: ctx.clone(),
    });
    items.extend(item);
}

fn handle_element(
    out: &mut Out<'_>,
    stack: &mut Vec<Item>,
    (node, path, ctx): (Rc<Node>, String, Ctx),
) -> Result<(), ExtractError> {
    let name = node.html_name().unwrap_or_default();
    if name.is_empty() || NOT_CONTENT.contains(&name.as_str()) {
        return Ok(());
    }
    let ctx = child_ctx(out, (&node, &name), &ctx);
    if !is_block_element(&node, &name) {
        push_children(stack, &node, (&path, &ctx));
        return Ok(());
    }
    let children = node.children();
    let piece = Piece {
        name: &name,
        children: &children,
        element: Some(&node),
        path,
    };
    emit(out, piece, &ctx)
}

fn handle_item(out: &mut Out<'_>, stack: &mut Vec<Item>, item: Item) -> Result<(), ExtractError> {
    match item {
        Item::Element { node, path, ctx } => handle_element(out, stack, (node, path, ctx)),
        Item::Run { nodes, path, ctx } => {
            let piece = Piece {
                name: "p",
                children: &nodes,
                element: None,
                path,
            };
            emit(out, piece, &ctx)
        }
    }
}

/// Reads the blocks of one parsed page.
///
/// # Errors
/// [`ExtractError`] when the page holds too many blocks or one block is too large.
pub fn extract(dom: &Dom, page: &PageRef, rules: &ExtractRules) -> Result<Page, ExtractError> {
    let root = content_root(dom, rules).unwrap_or_else(|| dom_root(dom));
    let mut out = Out {
        page,
        rules,
        root,
        blocks: Vec::new(),
        chrome: Vec::new(),
        ordinal: 0,
    };
    let mut stack = start_items(dom);
    while let Some(item) = stack.pop() {
        handle_item(&mut out, &mut stack, item)?;
    }
    Ok(Page {
        origin: page.clone(),
        blocks: out.blocks,
        chrome: out.chrome,
    })
}

/// The first element of the document, outside the content until the container is reached.
fn start_items(dom: &Dom) -> Vec<Item> {
    let ctx = Ctx {
        in_content: false,
        chrome: None,
        list_depth: 0,
    };
    dom.walk()
        .into_iter()
        .find(|i| i.depth == 1)
        .map(|i| Item::Element {
            path: "html".to_owned(),
            node: i.node,
            ctx,
        })
        .into_iter()
        .collect()
}

/// A document with no element at all has nothing to read; any node serves as the (unused) root.
fn dom_root(dom: &Dom) -> Rc<Node> {
    dom.document()
}

/// The id a block would get; exposed so callers can pair blocks with their origin in tests.
#[must_use]
pub fn id_of(origin: &Origin) -> BlockId {
    origin.block_id()
}

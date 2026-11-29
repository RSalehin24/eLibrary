//! A read-only DOM built by an own `TreeSink`. Handles are reference counted, children own their
//! subtrees and parents are weak; dropping and walking are iterative, so a deeply nested
//! document cannot overflow the stack.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::guard::{MAX_OPEN_DEPTH, open_depth};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{Attribute, ExpandedName, QualName, local_name, ns, parse_document};

/// Most nodes a parsed document may hold.
pub const MAX_NODES: usize = 500_000;
/// Largest input accepted.
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The document has more than [`MAX_NODES`] nodes.
    TooManyNodes,
    /// The input is longer than [`MAX_INPUT_BYTES`].
    TooLarge,
    /// The input leaves more than [`crate::MAX_OPEN_DEPTH`] elements open at once.
    TooDeep,
}

#[derive(Debug)]
pub enum NodeKind {
    Document,
    Element {
        name: QualName,
        attrs: RefCell<Vec<Attribute>>,
        template_contents: RefCell<Option<Rc<Node>>>,
    },
    Text(RefCell<String>),
    /// Comments, doctypes and processing instructions; kept so the tree is complete, never read.
    Other,
}

#[derive(Debug)]
pub struct Node {
    parent: RefCell<Option<Weak<Node>>>,
    children: RefCell<Vec<Rc<Node>>>,
    pub kind: NodeKind,
}

impl Node {
    fn new(kind: NodeKind) -> Rc<Self> {
        Rc::new(Self {
            parent: RefCell::new(None),
            children: RefCell::new(Vec::new()),
            kind,
        })
    }

    /// The children in document order.
    #[must_use]
    pub fn children(&self) -> Vec<Rc<Node>> {
        self.children.borrow().clone()
    }

    /// The local name of an element in the HTML namespace, `None` for any other node.
    #[must_use]
    pub fn html_name(&self) -> Option<String> {
        element_name(&self.kind)
            .filter(|name| name.ns == ns!(html))
            .map(|name| name.local.to_string())
    }

    /// The value of attribute `wanted` (no namespace), when the node is an element that has it.
    #[must_use]
    pub fn attr(&self, wanted: &str) -> Option<String> {
        attr_value(&self.kind, wanted)
    }

    /// The text of a text node.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        text_cell(&self.kind).map(|text| text.borrow().clone())
    }
}

fn element_name(kind: &NodeKind) -> Option<&QualName> {
    match kind {
        NodeKind::Element { name, .. } => Some(name),
        NodeKind::Document | NodeKind::Text(_) | NodeKind::Other => None,
    }
}

fn text_cell(kind: &NodeKind) -> Option<&RefCell<String>> {
    match kind {
        NodeKind::Text(text) => Some(text),
        NodeKind::Document | NodeKind::Element { .. } | NodeKind::Other => None,
    }
}

fn attr_value(kind: &NodeKind, wanted: &str) -> Option<String> {
    let attrs = match kind {
        NodeKind::Element { attrs, .. } => Some(attrs),
        NodeKind::Document | NodeKind::Text(_) | NodeKind::Other => None,
    }?;
    let attrs = attrs.borrow();
    attrs
        .iter()
        .find(|a| a.name.ns == ns!() && &*a.name.local == wanted)
        .map(|a| a.value.to_string())
}

/// The children of a node nobody else holds, taken out so dropping it is shallow.
fn take_children(node: Rc<Node>) -> Vec<Rc<Node>> {
    match Rc::try_unwrap(node) {
        Ok(owned) => std::mem::take(&mut *owned.children.borrow_mut()),
        Err(_shared) => Vec::new(),
    }
}

/// Drops a whole subtree without recursion.
fn dismantle(mut pending: Vec<Rc<Node>>) {
    while let Some(node) = pending.pop() {
        pending.extend(take_children(node));
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        dismantle(std::mem::take(&mut *self.children.borrow_mut()));
    }
}

/// One node met while walking the tree, with its depth (the root's children are depth 1).
#[derive(Debug, Clone)]
pub struct WalkItem {
    pub depth: usize,
    pub node: Rc<Node>,
}

/// A parsed document.
#[derive(Debug)]
pub struct Dom {
    root: Rc<Node>,
}

impl Dom {
    /// The document node itself.
    #[must_use]
    pub fn document(&self) -> Rc<Node> {
        Rc::clone(&self.root)
    }

    /// Every node below the document, parents before children, siblings in order. Iterative.
    #[must_use]
    pub fn walk(&self) -> Vec<WalkItem> {
        walk_nodes(&self.root)
    }
}

fn walk_nodes(root: &Rc<Node>) -> Vec<WalkItem> {
    let below = |depth: usize, node: &Node| -> Vec<WalkItem> {
        node.children()
            .into_iter()
            .rev()
            .map(|node| WalkItem { depth, node })
            .collect()
    };
    let mut out = Vec::new();
    let mut stack = below(1, root);
    while let Some(item) = stack.pop() {
        stack.extend(below(item.depth + 1, &item.node));
        out.push(item);
    }
    out
}

struct Sink {
    document: Rc<Node>,
    /// Name given to the nodes that are not elements.
    unnamed: QualName,
    count: Cell<usize>,
    overflow: Rc<Cell<bool>>,
}

fn link(parent: &Rc<Node>, child: Rc<Node>) {
    *child.parent.borrow_mut() = Some(Rc::downgrade(parent));
    parent.children.borrow_mut().push(child);
}

fn parent_of(node: &Rc<Node>) -> Option<Rc<Node>> {
    node.parent.borrow().as_ref().and_then(Weak::upgrade)
}

fn index_of(parent: &Rc<Node>, child: &Rc<Node>) -> Option<usize> {
    parent
        .children
        .borrow()
        .iter()
        .position(|candidate| Rc::ptr_eq(candidate, child))
}

fn detach(node: &Rc<Node>) {
    let removed = parent_of(node)
        .zip(parent_of(node).and_then(|parent| index_of(&parent, node)))
        .map(|(parent, at)| parent.children.borrow_mut().remove(at));
    let _removed = removed;
    *node.parent.borrow_mut() = None;
}

/// Adds `text` to the text node that ends `parent`'s children, if there is one.
fn merge_text(neighbour: Option<&Rc<Node>>, text: &StrTendril) -> bool {
    neighbour
        .map(Rc::as_ref)
        .and_then(|node| text_cell(&node.kind))
        .map(|existing| existing.borrow_mut().push_str(text))
        .is_some()
}

fn last_child(parent: &Rc<Node>) -> Option<Rc<Node>> {
    parent.children.borrow().last().cloned()
}

fn child_at(parent: &Rc<Node>, at: Option<usize>) -> Option<Rc<Node>> {
    at.and_then(|at| parent.children.borrow().get(at).cloned())
}

/// Links the child unless the document is already over its node bound.
fn link_unless(overflow: bool, parent: &Rc<Node>, child: Rc<Node>) {
    if !overflow {
        link(parent, child);
    }
}

fn insert_if_placed(place: Option<(Rc<Node>, usize)>, node: Option<Rc<Node>>) {
    if let Some(((parent, at), node)) = place.zip(node) {
        insert_at(&parent, at, node);
    }
}

fn insert_at(parent: &Rc<Node>, at: usize, node: Rc<Node>) {
    detach(&node);
    *node.parent.borrow_mut() = Some(Rc::downgrade(parent));
    parent.children.borrow_mut().insert(at, node);
}

fn add_missing(target: &Rc<Node>, attrs: Vec<Attribute>) {
    let NodeKind::Element {
        attrs: existing, ..
    } = &target.kind
    else {
        return;
    };
    let mut existing = existing.borrow_mut();
    let fresh: Vec<Attribute> = attrs
        .into_iter()
        .filter(|attr| !existing.iter().any(|have| have.name == attr.name))
        .collect();
    existing.extend(fresh);
}

impl Sink {
    fn make(&self, kind: NodeKind) -> Rc<Node> {
        let count = self.count.get().saturating_add(1);
        self.count.set(count);
        self.overflow.set(self.overflow.get() || count > MAX_NODES);
        Node::new(kind)
    }

    /// Past the node bound nothing more is attached, so memory stays bounded.
    fn attach(&self, parent: &Rc<Node>, child: Rc<Node>) {
        link_unless(self.overflow.get(), parent, child);
    }

    fn text_node(&self, text: &StrTendril) -> Rc<Node> {
        self.make(NodeKind::Text(RefCell::new(text.to_string())))
    }

    fn append_text(&self, parent: &Rc<Node>, text: &StrTendril) {
        let merged = merge_text(last_child(parent).as_ref(), text);
        let fresh = (!merged).then(|| self.text_node(text));
        attach_all(self, parent, fresh.into_iter().collect());
    }

    fn insert_before(&self, sibling: &Rc<Node>, new_node: NodeOrText<Rc<Node>>) {
        let parent = parent_of(sibling);
        let at = parent.as_ref().and_then(|p| index_of(p, sibling));
        let node = parent
            .as_ref()
            .zip(at)
            .and_then(|place| self.prepared(place, new_node));
        insert_if_placed(parent.zip(at), node);
    }

    /// The node to insert at the place: the given one, or a new text node unless the text
    /// merged into the text node before the place.
    fn prepared(
        &self,
        (parent, at): (&Rc<Node>, usize),
        new: NodeOrText<Rc<Node>>,
    ) -> Option<Rc<Node>> {
        match new {
            NodeOrText::AppendNode(node) => Some(node),
            NodeOrText::AppendText(text) => self.unmerged_text((parent, at), &text),
        }
    }

    fn unmerged_text(
        &self,
        (parent, at): (&Rc<Node>, usize),
        text: &StrTendril,
    ) -> Option<Rc<Node>> {
        let before = child_at(parent, at.checked_sub(1));
        (!merge_text(before.as_ref(), text)).then(|| self.text_node(text))
    }
}

impl TreeSink for Sink {
    type Handle = Rc<Node>;
    type Output = Rc<Node>;
    type ElemName<'a> = ExpandedName<'a>;

    fn finish(self) -> Rc<Node> {
        self.document
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Rc<Node> {
        Rc::clone(&self.document)
    }

    fn elem_name<'a>(&'a self, target: &'a Rc<Node>) -> ExpandedName<'a> {
        element_name(&target.kind)
            .unwrap_or(&self.unnamed)
            .expanded()
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Rc<Node> {
        let template = flags.template.then(|| self.make(NodeKind::Document));
        self.make(NodeKind::Element {
            name,
            attrs: RefCell::new(attrs),
            template_contents: RefCell::new(template),
        })
    }

    fn create_comment(&self, _text: StrTendril) -> Rc<Node> {
        self.make(NodeKind::Other)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Rc<Node> {
        self.make(NodeKind::Other)
    }

    fn append(&self, parent: &Rc<Node>, child: NodeOrText<Rc<Node>>) {
        match child {
            NodeOrText::AppendText(text) => self.append_text(parent, &text),
            NodeOrText::AppendNode(node) => self.attach(parent, node),
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Rc<Node>,
        prev_element: &Rc<Node>,
        child: NodeOrText<Rc<Node>>,
    ) {
        match parent_of(element) {
            Some(_) => self.insert_before(element, child),
            None => self.append(prev_element, child),
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public: StrTendril,
        _system: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &Rc<Node>) -> Rc<Node> {
        template_of(target).unwrap_or_else(|| Rc::clone(target))
    }

    fn same_node(&self, x: &Rc<Node>, y: &Rc<Node>) -> bool {
        Rc::ptr_eq(x, y)
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Rc<Node>, new_node: NodeOrText<Rc<Node>>) {
        self.insert_before(sibling, new_node);
    }

    fn add_attrs_if_missing(&self, target: &Rc<Node>, attrs: Vec<Attribute>) {
        add_missing(target, attrs);
    }

    fn remove_from_parent(&self, target: &Rc<Node>) {
        detach(target);
    }

    fn reparent_children(&self, node: &Rc<Node>, new_parent: &Rc<Node>) {
        let moved: Vec<Rc<Node>> = std::mem::take(&mut *node.children.borrow_mut());
        attach_all(self, new_parent, moved);
    }
}

fn attach_all(sink: &Sink, parent: &Rc<Node>, children: Vec<Rc<Node>>) {
    for child in children {
        sink.attach(parent, child);
    }
}

fn template_of(target: &Rc<Node>) -> Option<Rc<Node>> {
    match &target.kind {
        NodeKind::Element {
            template_contents, ..
        } => template_contents.borrow().clone(),
        NodeKind::Document | NodeKind::Text(_) | NodeKind::Other => None,
    }
}

/// Parses `html` as a document. Fails for input over [`MAX_INPUT_BYTES`], for nesting beyond
/// [`MAX_OPEN_DEPTH`] and when the tree would exceed [`MAX_NODES`] nodes.
///
/// # Errors
/// [`ParseError::TooLarge`], [`ParseError::TooDeep`] or [`ParseError::TooManyNodes`].
pub fn parse(html: &str) -> Result<Dom, ParseError> {
    if html.len() > MAX_INPUT_BYTES {
        return Err(ParseError::TooLarge);
    }
    if open_depth(html) > MAX_OPEN_DEPTH {
        return Err(ParseError::TooDeep);
    }
    let overflow = Rc::new(Cell::new(false));
    let sink = Sink {
        document: Node::new(NodeKind::Document),
        unnamed: QualName::new(None, ns!(), local_name!("")),
        count: Cell::new(0),
        overflow: Rc::clone(&overflow),
    };
    let root = parse_document(sink, html5ever::ParseOpts::default()).one(html);
    if overflow.get() {
        return Err(ParseError::TooManyNodes);
    }
    Ok(Dom { root })
}

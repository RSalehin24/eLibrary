//! Parsing source HTML into a read-only tree (planning: block-ir, "Parsing rules"): a spec
//! compliant HTML5 parse (`html5ever`) into our own small tree, with a bound on the number of
//! nodes so hostile input cannot exhaust memory. Blocks are extracted from this tree by the
//! next stage; nothing here sanitizes or interprets content.

mod blocks;
mod dom;
mod guard;
mod inline;

pub use blocks::{ExtractError, ExtractRules, MAX_BLOCKS, extract, id_of};
pub use dom::{Dom, MAX_INPUT_BYTES, MAX_NODES, Node, NodeKind, ParseError, WalkItem, parse};
pub use guard::{MAX_OPEN_DEPTH, open_depth};

# Block IR

Status: DRAFT (reconciled with the single-pipeline design; kept from v1; requirements REQ-ING-013, 014; invariant INV-ING-014)

The intermediate representation that makes conservation checkable. It is an in-memory/pure-stage type; the persisted result is the curated document ([domain model](../domain-model.md), `curated_documents`), not a separate content-addressed store.

## Definition

```rust
pub struct Block {
    pub id: BlockId,             // hash(page sha256, dom_path, ordinal): stable across reruns
    pub kind: BlockKind,         // Heading{level 1..6} | Paragraph | ListItem{depth} | Quote | Image | Separator | TableRow | Verse
    pub text: DisplayText,       // NFC, whitespace-collapsed plain text
    pub html: SafeHtml,          // sanitized inline markup (strong, em, a, br, sup, sub, ruby)
    pub marks: Marks,            // strong_only, has_break, has_link, all_caps, ends_with_danda, ...
    pub origin: Origin,          // page url_key, page sha256, dom path, ordinal in page
}
pub struct Page { pub origin: PageRef, pub blocks: Vec<Block>, pub chrome: Vec<ChromeBlock> }
```

## Parsing rules (HTML to blocks)

1. Parse with a spec-compliant HTML5 parser; never regex HTML. (Any parser crate needs owner approval and a row in the dependency policy.)
2. Select the main content container via the adapter (`entry-content` equivalent); everything else is `chrome`.
3. Tag allow-list for blocks: `h1-h6, p, li, blockquote, pre, figure/img, hr, tr`. Other containers are unwrapped; children are processed in document order.
4. `<br>` inside a block keeps it as one block with `has_break`; the classifier may split it and records the split (ids derive from `(block id, line index)`).
5. `<p><strong>...</strong></p>` with no other text is marked `strong_only` (heading candidate).
6. `hr`, centered dots (`.`, `।`, `...`, `* * *`) become `Separator`.
7. Images keep resolved `src`, `alt`, dimensions; blocked if the scheme is not http/https/data-image. The image file is fetched by acquisition (GET only, same host allow-list) and referenced by its scrape-cache hash.
8. Inline `a` keeps `href` only when http(s) or an internal anchor; `javascript:` is dropped.
9. Whitespace: collapse runs; keep NBSP only as a mark; preserve ZWJ/ZWNJ in display text (they are removed only in matching keys).

## Chrome

Navigation, login prompts, "Bookmark", sharing, footer and empty containers are recognized by the adapter's chrome selectors and a ruleset phrase list. They are not discarded silently: they become `ChromeBlock{reason, origin}` and count in the ledger as `Dropped(SourceChrome)`.

## Conservation ledger

```
Ledger { input: Multiset<BlockId>, placed: Map<BlockId, Location>, dropped: Map<BlockId, ReasonCode> }
assert input == placed.keys + dropped.keys          // checked after every stage that consumes blocks
```

`ReasonCode` is a closed enum: `SourceChrome, DuplicateOf(BlockId), InlineTocSuperseded, TitleAuthorEcho, EmptyAfterNormalization, SeparatorOnly, PromotedCopy`. A new reason needs a reviewed plan change. A violation is a `ConservationFailure` review item and an `invariant_violation` metric, never a silent pass.

## Text layer

The concatenated `text` of a section's blocks (with `\n` between blocks) is the normalized text layer stored in the curated document with a hash. It is used for diffs and for the reader's optional in-book search; the reader re-derives its own anchors from the EPUB (anchors are a reader concern, not an ingestion output).

## As built (`crates/domain-document`, 2026-11-29)

Pure crate (no I/O), depending on `domain-text`, `domain-html`, `contracts-ids` and `sha2`. `BlockId` is the first 16 bytes of a SHA-256 over page hash, DOM path and ordinal (separated by a zero byte), `BlockId::split(line)` gives the id of a line of a split block, `Origin::block_id` is the only way `Block::new` sets an id. `Marks` is a set of `Mark` values (strong_only, has_break, has_link, all_caps, ends_with_danda, has_nbsp). `Ledger::from_input` refuses a repeated id, `place` and `drop_block` refuse an unknown or already accounted block, and `verify` reports blocks that are missing and drops `DuplicateOf(target)` whose target is not placed; `Location` is a `SectionId` and an index. Property tests: any split into placed and dropped verifies, and leaving out any one block is always reported. The HTML parser to blocks, the section tree and the classifier are not built yet (the parser needs a tree builder on `html5ever`, which is approved; `markup5ever_rcdom` is not in the register).

Parser, first slice (`crates/domain-parse`, 2026-11-29): `parse(html) -> Dom` runs `html5ever` into our own read-only tree (`Rc` nodes, weak parents, iterative drop and `walk`; own `TreeSink` with text merging, foster parenting handled by the spec algorithm, `<template>` contents kept apart). Bounds, all `ParseError`s: input at most 16 MiB (`TooLarge`), at most 500,000 nodes (`TooManyNodes`; nothing is attached past the bound) and an estimated nesting of at most 4,000 open elements (`TooDeep`; `open_depth` counts start tags that stay open minus end tags, ignoring void and optional-end-tag elements). The depth guard exists because `html5ever`'s time grows with the square of the nesting (measured, unoptimized: 20,000 nested `<div>` 9.5 s, 40,000 38 s). Not built: block extraction from this tree (main container, chrome, the `strong_only`, separator and image rules), `dom_path`, the adapter's selectors. 8 integration tests and 2 unit tests.

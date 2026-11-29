# Structure reconstruction — making it read like a printed book

Status: DRAFT (reconciled; pure stage, kept from v1; requirements REQ-ING-015, 016, 017, 018)

Goal: a `SectionTree` whose leaf order is exactly the book's reading order and whose nesting is exactly the author's.

## Output type

```rust
pub struct SectionTree { pub front: Vec<FrontSlot>, pub toc: TocPolicy, pub body: Vec<Node>, pub back: Vec<Node> }
pub struct Node { pub id: SectionId, pub title: DisplayText, pub kind: SectionKind, pub children: Vec<Node>,
                  pub own_blocks: Vec<BlockId>, pub source: SourceRef, pub evidence: Vec<Evidence> }
// SectionId = UUIDv5(book_id, source_key)  — stable under reorder-free rebuilds; source_key = canonical lesson/topic URL path or inferred-boundary hash
```
`toc` and `nav` are produced from this single tree by one function (INV-ING-015).

## Shapes (finite, classified once)

| Shape | Source signal | Strategy |
|---|---|---|
| `FlatLessons` | TOC of lessons, no topics | one chapter per lesson |
| `LessonTopicNested` | lessons with topic children | chapter → sections; parent kept |
| `MixedLessonsAndTopics` | some lessons have topics, some not | per-node |
| `Sectioned(<shape>)` | TOC has section headings (parts/volumes) | section headings become parent nodes without own body |
| `SinglePageHeadingSplit` | no TOC; headings in content | inference (below) |
| `SinglePageFlow` | no TOC; no usable headings | one chapter (title = book title) + review if long |
| `NoPublicBody` | nothing readable | request `needs_review` with a `LockedSource`/`IncompleteSource` review item |

## Type A - source TOC authoritative (REQ-ING-016, INV-ING-016)

1. Collect **all** TOC pages (paginated). Merge in source order into one tree (the "unified TOC").
2. Only `/lessons/...` and `/topic/...`-type entries are chapters; `/books/...` links are cross-references and are excluded (recorded as `Dropped(SourceChrome)` with link evidence).
3. A node with both children and its own body keeps the body as the first page of that node; the node's nav/TOC entry links to that page. A node with children and **no** body links to its first descendant page but is still shown (never replaced by its children).
4. Duplicate titles at the same level are kept distinct by source URL (`SectionId` from path); display titles may be disambiguated by a deterministic suffix only when identical (" (২)"), never merged.
5. Plain-text TOCs inside the first content page are removed **only if** a linked TOC exists; recorded `Dropped(InlineTocSuperseded)`.
6. The source's own body text is never split into extra chapters. Sub-headings inside a chapter remain in-chapter headings (anchors), not new TOC nodes — unless ruleset flag `expand_subchapters` is on **and** the gold set shows it increases fidelity for that shape (default off; resolves the legacy contradiction).
7. Completeness (INV-ING-018, REQ-ING-018) is checked against this tree: every leaf fetched or recorded empty-at-source.

## Type B - single page (REQ-ING-017, INV-ING-017)

Infer boundaries with scored evidence; never invent silently.

| Signal | Score | Notes |
|---|---|---|
| `h1–h3` | +3 | level maps to depth |
| `strong_only` short block (≤ 12 words, no sentence-final danda/period) | +2 | spec: counts as heading |
| Bengali boundary `. <text> .` (exact pattern) | +3 | only this exact pattern; not `..`, `...`, `\|` |
| Numeric/ordinal marker (`১।`, `অধ্যায় ২`, `প্রথম পরিচ্ছেদ`) at block start, followed by a short title or end of block | +2 | numbers inside prose are not markers |
| Isolated numeric block following a separator | +2 | |
| Block is the first after a long gap of prose and is short | +1 | |
| Block appears in a verified TOC-like list (links/anchors) | −3 | avoid TOC rows |

A boundary is accepted when score ≥ `boundary_threshold` (ruleset) **and** the resulting sequence is consistent: markers monotone (1,2,3…), segment lengths within configured ratio bounds. Inconsistent candidates → `AmbiguousStructure` review with the evidence displayed. Titles come from the heading text; untitled numbered chapters get the marker text.

## Ordering and page order

The tree is placed into the fixed page order ([builder](../builder/README.md)): Cover, Title, Book Info, Dedication, Front sections, TOC, body chapters, End sections. Front and back come from [classification](../classification/README.md); the body tree is from this stage. Chapters are never reordered by title or ordinal; **source order wins**, and a source whose numbering disagrees with its order is flagged (`AmbiguousStructure`) rather than corrected.

## Invariants checked (pure validators)

- Leaves ↔ reading positions bijection; ids unique.
- Tree depth ≤ 6; node count ≤ 5,000.
- Type A: tree ≅ source TOC (shape and normalized titles).
- Every inferred node (Type B) has ≥ 1 evidence.
- No empty leaf without a recorded reason.

## Where it runs

The `curate` job runs this stage as a pure function of the scrape manifest and the ruleset ([orchestration](../orchestration/README.md)); its output is part of the curated document. Titles compared with the catalog use `exact_key` only; the loose key never changes a tree.

## As built (`domain-document`, 2026-11-29)

`SectionTree`, `Node`, `FrontSlot`, `SourceRef` (`Toc{path}` or `Inferred{boundary_hash}`), `Evidence`, `Confidence` and `EmptyReason` exist as pure types. `SectionTree::validate` returns every `TreeIssue` (empty when sound): depth above 6, more than 5,000 nodes, a repeated section id, a block that is the own block of two places, a leaf with no blocks and no `EmptyReason`, an inferred node with no evidence. `reading_order` lists front pages, then the body (a parent's own blocks before its children), then the back matter. `place_in(&mut Ledger)` places every block at its section and position, so the conservation check runs on the tree itself. Traversal is iterative and stops at 5,001 nodes. Shapes as built (`classify_shape(toc_tree, blocks, rules) -> Shape`, `shape.rs`): a non-empty source tree is `Toc(FlatLessons | LessonTopicNested | MixedLessonsAndTopics)` by how many top-level lessons have children, or `Sectioned(nesting of the lessons)` when top-level nodes are `Part`; with no tree, no blocks is `NoPublicBody`, a block scoring at the Type B threshold is `SinglePageHeadingSplit`, else `SinglePageFlow`. The Type A builder does not yet produce `Part` nodes (a source signal for parts is not specified, so `Sectioned` is only reachable from a tree built elsewhere). 3 tests.

Type A as built (`crates/domain-structure`, 2026-11-29): `build_type_a(book, entries, rules)` takes the unified contents in source order (`TocEntry {path, title, depth}`) and the ruleset's prefixes (`TocRules`), keeps the entries with a chapter prefix, records the rest in `excluded` (`CrossReference`, `NotAChapter`, `RepeatedPage`, `BeyondLimit` after 5,000 kept entries), nests by depth (a jump deeper than one level nests one level only, the first entry is always top level), gives every node `section_id(book, path)` (UUIDv5, checked against the published vector) and numbers identical sibling titles " (২)", " (৩)" in Bengali digits. Depth 0 nodes are chapters, deeper ones sections. `attach(tree, pages)` gives each node its page's blocks or marks it `EmptyAtSource`, and returns the pages no node asked for. After attaching, `validate` and `place_in` on the ledger give the bijection and conservation checks. Type B as built (`domain-structure`, `boundary.rs` and `type_b.rs`, 2026-11-29): `score_blocks(blocks, BoundaryRules)` gives each block with a signal a `Scored {index, score, signals, marker, title}`; the signals and weights are the table above (`Heading` +3, `ShortStrong` +2, `DottedTitle` +3 for exactly `. text .`, `OrdinalMarker` +2 for a Bengali or ASCII number plus `।` `.` `)`, or `অধ্যায় N`, or an ordinal word (প্রথম to দশম) plus `পরিচ্ছেদ`/`অধ্যায়`, in each case at the block start and followed by at most `short_words` words, `NumberAfterSeparator` +2, `ShortAfterGap` +1, `InLinkList` -3 for a run of at least `toc_run` linked blocks); each signal has a `rule_id` (`type_b.heading`, ...). `build_type_b(TypeBInput {book, title, blocks}, TypeBRules)` accepts boundaries at `threshold`, then returns `TypeB::Tree` or `TypeB::Ambiguous(Ambiguity {accepted, problems})`: problems are chapter numbers that do not rise at one depth (`MarkerOrder`), a segment more than `max_length_ratio` times the median text length or less than 1/ratio of it (`SegmentTooLong`/`TooShort`, only with 3 or more segments) and more than 5,000 boundaries. Inferred nodes get `SourceRef::Inferred` with the boundary block's id, a `section_id` of `UUIDv5(book, "inferred:<block id>")` and one `Evidence` (the signals' rule ids joined by `+`, confidence `score / 8` clamped); the boundary block stays the first own block of its section (nothing is dropped, so conservation holds without a drop reason). No boundary at all gives one chapter titled with the book's title (`type_b.single_flow`); text before the first boundary becomes an opening section titled with the book's title (`type_b.lead_in`). Depth: headings by level relative to the shallowest accepted heading, other boundaries one level below the deepest heading (0 when there is no heading), never more than one below the previous boundary. Defaults (my choices, ruleset values TBD): threshold 3, short 12 words, gap 5 blocks, contents run 3, ratio 20. 9 tests (`tests/type_b.rs`) and 2 unit tests; no property test yet and no gold boundary F1 (TST-ING-018 is `gold`). The shape classifier and `Sectioned` are not built.

Navigation as built (`domain-structure::Navigation::from_tree(tree, labels)`, 2026-11-29): the one producer of the nav document, the NCX and the in-book contents page (INV-ING-015); all three are views of one value (`nav()` and `ncx()` are the same slice, `contents_page()` is its body entries, empty when `TocPolicy::Omit`). A page is a front slot or a node with blocks; `pages()` lists them in reading order (front, body, back), each once, `page_number` is the 1-based position. A node with blocks links to itself; a node without a body but with a page beneath it is still listed and links to its first descendant page; a node with no page at or below it is not listed and is recorded in `unlinked()` (an href that does not resolve would fail the audit; my choice, not in the plan). Front entries: dedication and book information take the labels the builder passes in the book's language, a named front slot its own title, an unnamed one is a page without an entry, an empty slot is neither. Entries carry depth, part and `play_order` 1..n. 6 tests incl. a property test (bijection, targets never run backwards, play order, every node listed or unlinked, never both).

# Classification — front matter, dedication, book info, residual

Status: DRAFT (reconciled; pure stage, lexicons stored in the ruleset; requirements REQ-ING-019, 020, 021, 022)

Replaces the legacy order-dependent mutate-and-decompose passes with **sequence labeling under a grammar**: each block receives exactly one label, with evidence. Conservation therefore holds by construction.

## Scope

Runs inside the `curate` job. Applies to the region before the first body chapter (front), the region after the last (back), and — for Type B books — the first segment. It never alters Type A body chapters.

## Labels (closed set)

`Title`, `Subtitle`, `AuthorLine`, `BookInfoKV`, `BookInfoLine`, `Dedication`, `FrontHeading(name)`, `FrontProse`, `Epigraph`, `Preface` (named front), `Separator`, `InlineToc`, `Chrome`, `BackHeading(name)`, `BackProse`, `Body`, `Unclassified`.

## Features per block

Position (index from start, relative to first body), kind, length, word count, `strong_only`, `ends_with_danda`, lexicon hits (role labels, publisher words, address words, edition words, month names, dedication markers, front-heading names), `key: value` shape (separators `:`, `ঃ`, `–`, `—`, `/`), digit ratio, script ratio (bn/latin), similarity to book title/author hints (from catalog hints), duplication with other blocks (normalized signature).

## Emission scores

Each label gets a score from ruleset rules (explicit, individually named `rule_id`s, each unit-tested): e.g. `dedication.marker_heading` (block text equals `উৎসর্গ` or equivalent, strong/heading) → `Dedication` +5; `kv.role_label` → `BookInfoKV` +4; `title.echo` (block equals title ± author) → `Title`/`AuthorLine` +4 and `TitleAuthorEcho` duplicate marker; `toc.list_shape` → `InlineToc` +4; `chrome.phrase` → `Chrome` +5; unknown → `FrontProse` +1 baseline.

## Grammar (transition constraints)

A region is a sequence matching (informally):

```
Front := Title? Subtitle? AuthorLine* ( BookInfo | Dedication | NamedFront | Unnamed | InlineToc | Separator )* Body
BookInfo   := ( BookInfoKV | BookInfoLine )+
Dedication := DedicationHeading Dedication{1..k}            (ends at Separator, FrontHeading, KV, or length cap 600 chars)
NamedFront := FrontHeading(name) FrontProse+                (name ∈ ruleset list OR explicitly titled in source)
Unnamed    := FrontProse+                                   (between separators)
```

Decode with dynamic programming (Viterbi over the label sequence): maximize Σ emission + Σ transition scores subject to grammar legality. Ties break deterministically (lowest label order, then earliest boundary). The decoder outputs the best sequence **and** the margin to the second best (confidence).

## Post-decode rules (from the legacy specification, now explicit)

| Rule | Behavior | Reason code if dropped |
|---|---|---|
| R1 Title-only front | A front region consisting only of title (+author) creates **no** preamble | `TitleAuthorEcho` |
| R2 KV → Book Info | Blocks labeled `BookInfoKV/Line` go to Book Info, not front sections | — |
| R3 Dedication separation | `Dedication` blocks go to the Dedication page only; mixed blocks are split at the inline marker (recorded split) | — |
| R4 Duplicate content | A block whose normalized signature (≥ 20 chars) already exists in a more specific location is dropped | `DuplicateOf(id)` |
| R5 Residual | Remaining `FrontProse` is checked for *new information* (signature not present elsewhere, ≥ N words); new KV → Book Info; new prose → unnamed front section | `EmptyAfterNormalization` if nothing new |
| R6 Naming | Titled sections keep their title on page and nav; unnamed sections show **no heading on the page**, nav label `অন্যান্য`/`Others` (+index when several) | — |
| R7 Plain-text TOC | `InlineToc` removed only if a linked TOC exists | `InlineTocSuperseded` |
| R8 Language | Labels and nav titles in the book language (INV-ING-021) | — |

## Confidence and review

Each region's confidence = min over decisions of (margin-normalized score). Below `front_confidence_threshold`, or any block left `Unclassified`, the item goes to `LowConfidenceEntity`/`AmbiguousStructure` review **with the blocks highlighted and the top-2 labelings**; the curator's choice is stored as an override input and replayed on reprocess.

## Why not a learned model first

The grammar plus lexicons is explainable, testable per rule, and works with the small gold set. A learned scorer (e.g. a linear model over the same features) may replace hand-set weights later if gold metrics justify it (ruleset change, same gates). Local inference is explicitly out of v1.

## Lexicon spelling rule

All lexicon words (dedication markers such as উৎসর্গ, role labels such as লেখক, অনুবাদক, সম্পাদক, সংকলক, publisher words such as প্রকাশক, প্রকাশনী, edition words such as সংস্করণ, প্রথম প্রকাশ, and front-heading names) are stored with their full vowel signs and compared as whole tokens after `exact_key` (see [Bengali normalization](../domain-model.md)). The legacy lists lost vowel signs and matched by substring; both are forbidden. Every lexicon file has golden tests that fail if a listed word differs from its correct spelling or if a longer word containing it matches.

## As built (`crates/domain-classify`, 2026-11-29)

Pure crate. `decode(&impl Grammar, emissions) -> Option<Decoded {path, score, margin}>` is the Viterbi decoder over label indexes: the caller supplies per-block emission scores and a `Grammar` (`labels`, `start`, `step`, `end`; `None` makes a transition illegal). It keeps the two best entries per label and position, so `margin` is the exact score difference to the second best distinct sequence (`None` when only one legal sequence exists); ties break deterministically (higher score, then lower last label, then the earlier entry). Checked against exhaustive search on random grammars (property test) and for determinism. Front region (`labels.rs`, `rules.rs`): `Label` is the closed set (the README's labels with `FrontHeading` and `Preface` kept as written; `BackHeading` and `BackProse` are left for the back region), `FrontGrammar` is `Title` only first, `Subtitle` only after `Title`, `AuthorLine` only in the title group, `Body` absorbing and the only end, `Unclassified` never chosen. `classify_front(front_blocks, &Lexicons, &Hints) -> Option<Classified {decisions, score, margin}>` appends the first body block as a last position (only `Body` fits it) and returns one `Decision {label, rules}` per front block, the `rules` being the named rules that support the chosen label. Rules built, with their scores: `dedication.marker_heading` +5 (the whole text is a marker and the block is a heading or `strong_only`), `kv.role_label` +4 (the part before the first `:`, `ঃ`, `–` or `—` is a whole entry of the info-keys lexicon), `title.echo` and `author.echo` +4 (equal by `exact_key` to the hint), `toc.list_shape` +4 (a linked block), `chrome.phrase` +5 (a short block holding a chrome phrase), `separator.kind` +5, `front.heading_name` +4; unknown text is `FrontProse` +1. Transition scores are all 0. 6 tests (`tests/front.rs`). Not built: the rules `title.echo` for `Subtitle`, `kv.positional` templates, `Epigraph`, `Preface` and `BookInfoLine` emissions, the confidence threshold and the review items, the lexicon files themselves.

### Back region and post-decode rules as built (2026-11-29)

**Back region** (`back.rs`): `BackGrammar` allows only `BackHeading`, `BackProse`, `Separator` and `Chrome`, in any order (no title group, book info, dedication or `Body`; the front grammar in turn refuses `BackHeading` and `BackProse`, so `LABELS` has 17 entries). `classify_back(blocks, &BackLexicons {back_headings, chrome_phrases}) -> Option<Classified>`: `back.heading_name` +4 (a heading or `strong_only` block whose whole text is an entry), `chrome.phrase` +5, `separator.kind` +5, unknown text `BackProse` +1; an empty region gives an empty result.

**Post-decode rules** (`dispose.rs`): `dispose(blocks, decisions, &Context {params, linked_toc, elsewhere}) -> Option<Disposed {fates, sections}>` (`None` when the lengths differ). One `Fate` per block: `BookInfo`, `Dedication`, `Section(i)` or `Dropped(ReasonCode)`. R1: a `Title`, `Subtitle` or `AuthorLine` that an echo rule supported is dropped `TitleAuthorEcho`, so a front of title and author alone leaves no section. R2: `BookInfoKV` and `BookInfoLine` go to Book Info. R3: the `Dedication` marker (dropped `PromotedCopy`, I-40: the builder writes the page title) starts a run that takes the following prose until a separator, a heading, a key line, or the cap (`dedication_cap_chars`, 600; a block that would pass it starts a section instead); splitting a mixed block at an inline marker is **not built** (it needs a split of the sanitized HTML). R4: blocks placed in Book Info, the Dedication or a section are compared by `exact_key` when at least `duplicate_min_chars` (20) long; the most specific place keeps the text (Book Info, then Dedication, then a section; the earliest on a tie; anything in `elsewhere` beats everything here) and the others are `DuplicateOf(kept)`; headings are never compared. R5: prose with no letters left after normalization, or fewer than `min_residual_words` words, is `EmptyAfterNormalization`. R6: a heading starts a named section (its block is the section's heading), prose without one goes to an unnamed section, a separator closes the run; an unnamed section that lost all its blocks disappears and the indexes are renumbered; the nav label "Others" and its index belong to the builder, which receives only whether a section has a heading. R7: `InlineToc` is dropped `InlineTocSuperseded` only when `linked_toc`, else kept as prose. R8 is the builder's (labels and nav titles in the book language). `Chrome` is dropped `SourceChrome`, `Separator` `SeparatorOnly`. My choices, not in the plan: the three numbers above (20 is the plan's, the other two are mine, `min_residual_words` 1 so nothing is dropped as short until the gold set says otherwise), and a title echo drops the block rather than keeping it on the title page. 12 example tests (back region included) and 1 property test (one fate per block, duplicates point at placed blocks, section indexes valid, no empty unnamed section) in `tests/dispose.rs`.

**Placement** (`place.rs`): `place_front(book, blocks, &Disposed) -> Placed<FrontSlot> {items, drops}` gives the slots in page order (Book Info, Dedication, then the sections as they came; a page with no block is not emitted); a named section's heading text is the slot title and the heading block is dropped `PromotedCopy` (I-40). `place_back(book, (blocks, &Disposed), (unnamed, confidence)) -> Placed<Node>` gives one back node per section with blocks (kind `Section`, source `Inferred` with the first block's id as boundary, evidence rule `back.section` with the given confidence); an unnamed one is titled by `unnamed(i, n)`, so the book's language and digit form stay the caller's (R6, R8). Ids are `section_id(book, "front:book-info" | "front:dedication" | "front:<n>" | "back:<n>")`, stable for equal input. `drops` holds every dropped block with its reason, so `tree.place_in(&mut ledger)` plus the drops account for every input block (property test over random regions, with `SectionTree::validate` empty). Not built: a back node that has a heading but no blocks is not emitted (its heading is dropped), the confidence value itself (the caller derives it from the margin), nested back sections.

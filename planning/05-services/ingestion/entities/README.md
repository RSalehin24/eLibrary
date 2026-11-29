# Entities — recognition, resolution, duplicates

Status: DRAFT (reconciled with the exact-key duplicate rule; extraction rules kept from v1; requirements REQ-ING-019, 022, 023)

## 1. What is extracted

| Entity | Typical forms in the source | Output |
|---|---|---|
| Title / subtitle / original title / volume | page `<title>` "Title – Author", title page lines, `মূল:` | `DisplayText` + evidence |
| Writer, translator, editor, compiler, illustrator, cover artist | `লেখক`, `অনুবাদ ও সম্পাদনা – ফারুক হোসেন`, `ভাষান্তর`, `সংকলক`; slash/dash lists; byline in title | `Credit{role, raw, candidates[]}` (many roles per person allowed) |
| Publisher, address | `প্রকাশক`, `প্রকাশনী`, address words, city names | `Org` + `address?` |
| Edition / first published / date | `প্রথম প্রকাশ`, `সংস্করণ`, month names, years (Bengali/ASCII digits) | normalized date or text |
| Series, category, language, page count, price, ISBN | KV pairs, source terms (`entry-terms-series/category`), detection | typed fields |
| Dedication | per classification | text |

## 2. Recognition pipeline

1. **Segment** the Book-Info candidates into *fragments*: split on newlines/`<br>`, ` / `, ` – `, `।` (danda) only when a fragment boundary also has a label word.
2. **Label detect**: match known labels (versioned alias table per field; Bengali + English; spacing/diacritic variants) with longest-match; a fragment `label SEP value` is a KV. Role words may combine (`অনুবাদ ও সম্পাদনা`) → multiple roles.
3. **Positional KV** (no label): the legacy ordered form "title / series / author / translator and editor" is parsed by an ordered template set (ruleset) with each template carrying prior probability; template choice must be unambiguous or goes to review.
4. **Value split**: multiple values split on `,`, `ও`, `এবং`, `&`, ` and ` only inside a person-list context (not inside titles).
5. **Name recognition (positive, not only negative)**: a candidate is a `PersonName` when it matches the name grammar: optional honorific (`ড.`, `সৈয়দ`, `মোহাম্মদ`…), 1–4 name tokens from/like the name lexicon or capitalized Latin tokens, initials allowed (`জে. কে. রাউলিং`), no verb morphology, no sentence punctuation, not in `NonPerson` lexicons (months, cities, topic words, role words). Each rule contributes a score (the legacy negative rules become **features**, not hard vetoes) → `Confidence`.
6. **Organization recognition**: publisher keywords (`প্রকাশনী`, `পাবলিকেশন্স`, `Press`, `Books`…) raise org score; address fragments are split off by address lexicon + digits + separators (`,`).
7. **Dates**: parse Bengali/ASCII digits; Bengali month names; ranges; ambiguous → keep as text.

Every output item: `{value, kind, role?, evidence: [BlockId…], rule_ids, confidence}`.

## 3. Linking to catalog contributors

Ingestion extracts credits (name, role, raw text, `exact_key`, evidence, confidence) into the curated document and sends them with the candidate version. Linking a credit to a catalog contributor (agent) and its aliases is done by the catalog on intake and in its own audited agent management; ingestion never merges, edits or creates agents, and a name is never an identity key. The HTTP contract has no ingestion-to-catalog agent-resolution route; whether ingestion needs one to flag unknown spellings before publishing is an open question for the catalog design (reported, not decided). Latin and Bengali spellings of one person connect only through catalog aliases.

## 4. Work, translation, edition: the duplicate rule

The one decision procedure is the rule in the [domain model](../domain-model.md) section 9 (REQ-ING-023, INV-ING-023): exact normalized title key plus author, category and edition, compared by `exact_key` set equality or overlap, run through catalog `POST /internal/books/match` over catalog rows. Ingestion supplies the keys and owns the review state (`duplicate_reviews`). Summary of what binds this stage:

- No substring matching, no fuzzy threshold, no automatic merge. Outcomes are `exact_duplicate`, `new_edition`, `new_work`, `needs_review`.
- Same title with disjoint authors is a different work; same title and author with a different edition is a new edition; all equal is an exact duplicate (refused for `create new`, the source URL linked). A differing translator means a different book (`new_work`, D-92); a missing or low-confidence author, or a match against a soft-deleted book is `needs_review`.
- Near matches (equal `loose_key` with different `exact_key`, equal title key) are listed with evidence side by side for a human; they never change the outcome.
- Work and edition grouping is not modelled (open point O-3): "new edition" is the operator's `create_as_new_edition` action.
- The decision is stored and replayed as an input on reprocess.

## 5. Catalog hints vs page facts

Archive-listing text is the weakest source, the book page `<title>`/terms stronger, the in-book title page strongest. Conflicts are recorded as evidence with precedence `title_page > book_page_terms > archive_hint`; disagreement above a threshold becomes `LowConfidenceEntity` review.

## 6. Measures (gold)

Per-field precision/recall/F1 for each role, publisher, edition, date; duplicate-rule accuracy on labeled pairs. Targets: [G-3](../../../00-charter/goals-and-non-goals.md).

## 7. Marker words (correct spellings)

Role and label words are lexicon data with full vowel signs, matched as whole tokens after `exact_key`; they are never matched by substring and never stored vowel-stripped.

| Meaning | Words |
|---|---|
| Writer | লেখক, রচনা, লিখিত |
| Translator | অনুবাদক, অনুবাদ, ভাষান্তর |
| Editor | সম্পাদক, সম্পাদনা |
| Compiler | সংকলক, সংকলন |
| Adaptation | রূপান্তর |
| Original (title) | মূল |
| Publisher | প্রকাশক, প্রকাশনী |
| Edition / first published | সংস্করণ, প্রথম প্রকাশ |

Title-author splitting on a marker word (for example a page title "Title – Author", or a "মূল:" prefix) happens only when the marker is a whole token. Compound roles such as "অনুবাদ ও সম্পাদনা" yield several roles. Ordinal words (প্রথম, দ্বিতীয়, তৃতীয়) map to digits only as whole tokens, so প্রথমা is never altered. Honorifics (ডক্টর, ডঃ, ড., অধ্যাপক, জনাব, মৌলভী, মো:) go to a separate `honorific` field and never cause rejection.

## As built (`crates/domain-entities`, 2026-11-29)

Pure crate on `domain-ruleset` and `domain-text`; first slice, book-information lines only. `parse_info_line(text, &Labels) -> Option<InfoLine {fields, value}>` splits at the first of `:`, `ঃ`, `–`, `—` and accepts the line only when the label is made entirely of known labels: the label is split at connectors (`,` `;` `&` `/` and the whole words ও, এবং, and) and each piece must be a whole entry of the lexicon of some field (`Field::Role(Writer | Translator | Editor | Compiler | Adaptation)`, `Publisher`, `Edition`, `FirstPublished`, `Original`), so `অনুবাদ ও সম্পাদনা` gives two fields, `লেখকগণ` gives none, and one unknown piece spoils the label. `split_list` is the one list splitter (labels and people). `assess(candidate, &NameLexicons {honorifics, non_person}) -> Person {honorific, name, verdict, score, rules}` implements step 5 as named features with scores, not vetoes: `name.token_count` +2 (1 to 4 tokens), `name.too_many_tokens` -3, `name.digit` -4, `name.punctuation` -4 (`।`, `!`, `?`, `;`, quotes, brackets), `name.non_person` -6 (a non-person lexicon entry occurs as whole tokens), `name.shape` +2 (every token letters, optionally closed by a full stop, so initials such as জে. pass), `name.honorific` +1; leading honorific tokens are split off into `honorific`; verdict `Person` from 3, `Doubtful` from 0, else `NotPerson`; an empty name is `NotPerson`. `credits(line, &NameLexicons)` pairs each person of the value with each role of the label. `parse_date(text, &Months) -> Option<PartialDate {year, month}>` reads `year` or `month year` after `exact_key` folding (Bengali and ASCII digits, punctuation dropped); only years 1800 to 2100 count, because a lower four-digit year may be a Bengali-calendar year, and anything else stays text. 9 tests incl. a property test (splitting loses no word). My choices, not in the plan: the feature scores and the verdict thresholds (provisional until the gold baseline), the year range, `Months` as one lexicon per month number. Not built: positional templates (step 3), the version of the alias tables as ruleset files, evidence (`BlockId`s) and confidence on outputs (the caller attaches the block).

Duplicate decision (`duplicate.rs`, same day): `classify_match(ProbeFacts {authors_confident, has_category}, &[CandidateFacts]) -> Decision {outcome, reason, decisive}` is the table of domain model section 9 over the facts catalog's `POST /internal/books/match` reports for books with an equal title key (its `evidence`; near matches are not an input, so they cannot change the class). `CandidateFacts` is `deleted`, `authors` (`CandidateHasNone`, `Disjoint`, `Shared`) and `category`, `edition`, `translators` as `Same`/`Differs`. Per candidate: no author on record gives `NeedsReview(CandidateAuthorMissing)`; disjoint authors or different translators `NewWork` (D-92); shared authors with a different edition `NewEdition`; same edition and a shared category `ExactDuplicate`; same edition and no shared category `NeedsReview(CategoryDiffers)` (the table has no row for it); an exact duplicate or new edition of a soft-deleted book `NeedsReview(MatchesDeletedBook)`. The probe's author uncertain is always `NeedsReview(AuthorUncertain)`; no candidate is `NewWork` with a category and `NeedsReview(CategoryMissing)` without (rule 6 reads "complete author and category"). Several candidates resolve by precedence `ExactDuplicate`, `NeedsReview`, `NewEdition`, `NewWork` (my choice) and `decisive` lists the indexes that decided. Source identity (rule 1) is not here: it needs `book_sources`. 8 tests incl. 3 property tests (an uncertain author is always a review; the class does not depend on candidate order; an exact duplicate is never a deleted book). Not built: building the probe keys from a curated document and mapping catalog's JSON to `CandidateFacts` (the `curate` job), the stored review state.

Organizations (`orgs.rs`, same day): `assess_org(value, &OrgLexicons {publisher_words, address_words}) -> Option<Org {name, address, verdict}>` splits a publisher value at commas; the first piece is always the name, the address starts at the first later piece that holds a digit or an address word (whole tokens) and runs to the end; the verdict is `Publisher` when the name holds a publisher word, else `Doubtful`; `None` when no name is left. 4 tests (the Bengali digits and the longer-word negative included). My choice: comma pieces only, so a `/` inside a house number stays whole.

Edition numbers (`editions.rs`): `edition_number(text, &Ordinals) -> Option<u32>` reads the first whole-token ordinal word (one lexicon per number) or plain number of 1 to 99 after `exact_key` folding; প্রথমা is not প্রথম, and a year such as ২০১৫ is not an edition. The text stays the edition's label. 1 test. The cap of 99 is my choice.

Series, positional templates and evidence (`series.rs`, `templates.rs`, `evidence.rs`, 2026-11-29): `parse_series(text, &volume_words) -> Option<Series {name, volume}>` reads a volume at the end only: the last two words are a volume word (whole token from a lexicon, `খণ্ড`, `ভাগ`) and a number of 1 to 999 (Bengali or ASCII digits, so a year is not a volume); the name is the rest without hanging `,` `-` `–` `—` `:` `(` `[` `/`; no name left gives `None`, a volume is never dropped because volume 1 never equals volume 10 (domain model section 9, rule 3). Positional templates (step 3): `Template {id, slots, prior}` with `Slot::{Title, Series, Credits(roles)}`; `TemplateSet {templates, lexicons, min_margin}.choose(lines) -> Choice` takes lines without a label (the caller removes labelled ones with `parse_info_line`) and lets only templates with as many slots as lines compete. Fit = prior + per slot: a `Credits` slot adds +2 per `Person`, 0 per `Doubtful`, -4 per `NotPerson` piece (-4 for no piece), a `Title` or `Series` slot -1 when the whole line assesses as a person, else 0. The best is `Chosen(Matched {template, score, margin, assigned})` when it leads the next by at least `min_margin` (or is alone, margin `None`); otherwise `Ambiguous {templates}` lists every template within the margin; `NoTemplate` for no template of that size or a blank line. Ties are broken by template id only to order the list, never to choose: an exact tie is always ambiguous, and the result does not depend on the order of the templates (property test). `Assigned.credits` holds one credit per person and role. Evidence (`evidence.rs`): `Found<T> {value, evidence: domain_document::Evidence}`, `Source {blocks, rule_id}`, `found(value, source, confidence)`, `found_credits(credits, source)` (confidence from the name score), `person_confidence` (score over the best possible 5), `ratio_confidence(part, whole)` (clamped to 0..1); the extractor name is `domain-entities`. The recognizers stay pure on text and the caller attaches the `BlockId`s; `domain-entities` now depends on `domain-document` (workspace path, no new external crate). 9 tests (`tests/templates.rs`) incl. a property test. My choices, not in the plan: the fit scores (+2, 0, -4, -1), `MAX_VOLUME` 999, the confidence scale (provisional until the gold baseline), volume words as a lexicon the caller supplies. Not built: template files (`templates/*.toml`) and their reader, the confidence of a template choice (the caller turns `margin` into one with `ratio_confidence`), series from a labelled line (`entry-terms-series`), category, language, page count, price and ISBN fields.

Book facts from a composed book (`domain-compose::facts_of(&Composed, &EntityRules) -> BookFacts`, 2026-11-29): reads the blocks of the `BookInfo` front slot line by line with `parse_info_line` and gives `credits` (per person and role, `found_credits`), `publishers` (`assess_org`; confidence 1.0 for a `Publisher` verdict, 0.5 for `Doubtful`, my choice), `editions` (`Edition {label, number}`), `first_published` (`parse_date`; a line whose date does not parse gives nothing), `original_titles`, each as `Found<_>` with the block id and rule id (`info.credit`, `info.publisher`, `info.edition`, `info.first_published`, `info.original_title`), and `unlabelled`, the ids of book-information lines with no known label, which are never guessed at. Not built: positional templates over the unlabelled lines (needs the template files), series, category, language, page count, price and ISBN, the precedence with catalog hints, and review items for low confidence. 4 tests (`tests/facts.rs`).

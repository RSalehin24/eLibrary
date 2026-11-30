# Rulesets and promotion gates

Status: DRAFT (reconciled; rulesets are files in the ingestion image, used by the curate and duplicate_check jobs; requirements REQ-ING-022, 030)

All interpretation knowledge (lexicons, label aliases, templates, thresholds, chrome phrases, normalizer settings) lives in versioned, immutable **rulesets**, never inline in code. This makes "what changed?" answerable and "did it get worse?" measurable.

## Layout

```
rulesets/<semver>/
  ruleset.json            version, normalizer_version, thresholds, feature flags (expand_subchapters, …)
  lexicons/*.txt          (UTF-8, NFC, full vowel signs, one whole token or phrase per line) roles, publishers, addresses, honorifics, month names, non-person words, front-heading names, dedication markers, chrome phrases
  templates/*.json        positional book-info templates with priors
  labels_bn.json, labels_en.json
  rules/*.md              one doc per rule_id: intent, examples (positive/negative) — each example is a unit test
  CHANGELOG.md
```

Rules reference lexicons by name; the build embeds a hash of the directory (`ruleset.hash`). A curated document records `(ruleset_version, hash, normalizer_version)`; it is reproducible from `(scrape cache, ruleset, overrides)`.

## Promotion workflow

```
edit on branch ──► CI: unit tests of every rule example
              └─► gold run (all gold books; stages 2–6) ─► GoldReport
GoldReport vs promoted ruleset:
   every metric ≥ promoted − 0   (no regression; ε = 0, INV-ING-030)
   conservation = 100%, determinism = 100%, epubcheck errors = 0
Candidate ─► shadow reprocess of published books' stored scrape cache (no publish) ─► diff summary (counts by change type) reviewed by an operator
          ─► Promote (tag, immutable) ─► new jobs use it; reprocess is explicit, never automatic
```

## Metrics (gold, per ruleset)

| Metric | Target |
|---|---|
| Structure exact-match (Type A) | ≥ 98% of books; 100% of canary shapes |
| Chapter-boundary F1 (Type B) | ≥ 0.95 |
| Writer / translator / editor F1 | ≥ 0.97 each |
| Publisher F1 | ≥ 0.95 |
| Edition/date field accuracy | ≥ 0.95 |
| Dedication detection F1 | ≥ 0.98 |
| Front-section presence accuracy (no phantom preambles) | ≥ 0.98 |
| Duplicate-policy accuracy (labeled pairs) | 100% on defined cases; NeedsReview rate reported |
| Review rate (items per book) | reported; target ≤ 0.15 after first ruleset |
| Conservation / determinism / epubcheck | 100% |

Targets are provisional until the first gold baseline (G6 reports actuals and adjusts via ADR).

## Governance

- A rule without an example is rejected in review.
- Removing a lexicon entry requires a gold run showing no regression.
- Emergency hotfix rulesets follow the same gates; the gate runtime is minutes (pure functions), so there is no shortcut.

## Lexicon correctness (Bengali)

Lexicon entries keep their vowel signs (for example লেখক, অনুবাদক, সম্পাদক, সংকলক, রূপান্তর, প্রকাশনী, উৎসর্গ); the legacy vowel-stripped lists are not imported. Entries are compared only as whole tokens after `exact_key`, never by substring. CI checks: every lexicon line is NFC and contains no ZWJ/ZWNJ; each rule example is a unit test with at least one negative example where a longer word contains the entry (for example প্রথমা versus প্রথম).

## As built (`crates/domain-ruleset`, 2026-11-29)

Pure crate, depending only on `domain-text`. `Lexicon::parse(name, text)` reads a lexicon file (one whole token or phrase per line; blank lines and `#` comments skipped) and reports every bad line with its number: `NotNfc`, `HasJoiner` (ZWJ or ZWNJ), `Duplicate` (equal after `exact_key`) and `Empty` (no letter or digit after `exact_key`). `is_exactly(text)` and `occurs_in(text)` compare `exact_key` tokens, so an entry matches only as consecutive whole tokens (প্রথমা does not match প্রথম; case, digit form and joiners of the text are folded). 4 tests. Not built (the JSON file readers and the directory hash were built later, see "JSON files as built"):  the example-as-test harness and the lexicon files themselves (the word lists need the owner's or the gold set's review).

Directory loader (`svc-ingestion::ruleset`, 2026-11-29): `load(dir)` reads every `lexicons/<name>.txt` (at most 200 files of at most 1 MiB, my limits; UTF-8; each parsed and checked by `Lexicon::parse`, a bad file is an error naming it) and hashes the file names and contents in name order with SHA-256 (the `ruleset.hash` of a curated document; the hash later came to cover the JSON files too, see "JSON files as built"). `Ruleset::front()`, `back()` and `entity_rules()` build the lexicon sets the classifier and the entity recognizers take, and a missing file is `RulesetError::Missing(name)`, never an empty list. The file names the code asks for: `dedication_markers`, `info_keys`, `front_headings`, `back_headings`, `chrome_phrases`, `label_writer`, `label_translator`, `label_editor`, `label_compiler`, `label_adaptation`, `label_publisher`, `label_edition`, `label_first_published`, `label_original`, `honorifics`, `non_person`, `publisher_words`, `address_words`, plus the optional numbered `month_1` to `month_12` and `ordinal_<n>` (a ruleset with none reads no dates and no edition numbers; my choice). 7 tests. The word lists themselves are not written: they need the owner's or the gold set's review.

JSON files as built (`svc-ingestion::ruleset_files`, `ruleset::load`, 2026-12-01, D-133): `load(dir)` now also requires `ruleset.json`, `labels_bn.json` and `labels_en.json` and reads every `templates/*.json` (none needed). All are strict (`deny_unknown_fields`; an error names the file). `ruleset.json` is `{version, normalizer_version, thresholds: {min_template_margin, min_chapter_chars}}`: `version` is 1 to 100 letters, digits, `.`, `-` or `_`; `normalizer_version` must equal this build's (`domain-text` `NORMALIZER_VERSION`), else the ruleset is refused, since its keys would not match; `min_template_margin` 0 to 100 feeds `TemplateSet::min_margin`, `min_chapter_chars` 0 to 100,000 feeds the audit's `AuditRules` (0 is off); the plan's `feature flags` have no consumer yet and are not in the file (an unknown key is refused, so one is added with its code). `labels_<language>.json` is `{contents, dedication, book_info, others}`, each 1 to 100 characters after trimming (the builder's page headings). `templates/*.json` is `{templates: [{id, prior, slots}]}` with `slots` of `{"kind": "title"}`, `{"kind": "series"}` or `{"kind": "credits", "roles": [writer, translator, editor, compiler, adaptation]}` (roles distinct, 1 to 5), 1 to 8 slots, an id of 1 to 100 letters, digits, `-` or `_`, `prior` -1000 to 1000, at most 200 templates a file, ids unique across all files. The hash covers every file's path and content in a fixed order (`ruleset.json`, the labels, `templates/*`, `lexicons/*`), so a changed threshold or heading moves it. `Ruleset` exposes `settings`, `labels` (by `bn` and `en`) and `templates`. 6 more tests in `tests/ruleset.rs`. Not built: the lexicon files themselves, the `rules/*.md` example-as-test harness, the audit's use of `min_chapter_chars` (the `build` executor).


# Builder - EPUB, preview, cover

Status: DRAFT (reconciled: runs in the ingestion worker as the `build` job; output is a candidate sent to catalog by the `publish` job; requirements REQ-ING-024, 025, 026, 027, 028)

Pure, deterministic functions of the curated document and the builder version. The build runs in `ingestion-worker`; there is no `content` service. The output is a build on the ingestion volume and is never visible until every gate passed and catalog publishes it automatically (D-49) ([orchestration](../orchestration/README.md)).

## Page order (fixed; empty pages omitted)

| # | Page | Condition |
|---|---|---|
| 1 | Cover | always (source image or generated), picture page |
| 2 | Title page | always |
| 3 | Book information (বই বিষয়ক তথ্য) | only if key-value info exists |
| 4 | Dedication (উৎসর্গ) | only if a dedication exists |
| 5 | Front sections | 0..n, only with real content |
| 6 | Table of contents | always, exactly one, content chapters only, nested |
| 7 | Chapters | at least 1 |
| 8 | End sections | 0..n |

Navigation (nav document and NCX) lists all pages 1-8 with nesting; the in-book TOC page lists only 7. Both come from the one `SectionTree` (INV-ING-015, INV-ING-026). The package adds no front TOC page beyond the nav document.

## Book Information page

Key-value lines only, in this order: title, writer, translator, editor, compiler, publisher, series/type, publishing date/edition, publisher address, other. Labels in the book's language only (English books get English labels, checked by a lint on the label tables `labels_bn`/`labels_en`). Prose never appears here. A value shown here is removed from front sections (INV-ING-020).

## Rules for the writer

| Concern | Rule |
|---|---|
| Escaping | XHTML is produced by a templating step with HTML escaping always on; titles, metadata and attribute values are escaped; scraped text is never concatenated into markup |
| Sanitizing | every section's HTML passes the allow-list sanitizer (`SafeHtml`): no script, event handlers, external loads, unknown URL schemes; idempotent (INV-ING-024) |
| Images | images fetched during scrape are validated by magic bytes and size, packaged under `OEBPS/images/`, links rewritten; a missing image is a validation issue, never a silent drop; no external URLs remain |
| Fonts | Noto Serif Bengali regular and bold (SIL OFL, embedding allowed; licence file kept with the asset) embedded under `OEBPS/fonts/` and referenced by `@font-face`; the generated cover uses the same font |
| OPF | complete: `dc:identifier` (`urn:uuid:` UUIDv5 over book id and version), title, `dc:language`, creators with roles, publisher, date, series metadata, `dcterms:modified` fixed from the document (not the wall clock), cover-image property |
| Navigation | both the EPUB 3 `nav.xhtml` (`epub:type="toc"` plus landmarks) and an NCX file, generated from the same tree (Kindle compatibility) |
| Structure | `mimetype` first and stored; `META-INF/container.xml`; one stylesheet; reproducible ZIP: fixed entry order, fixed timestamps, fixed compression level, no extra fields (INV-ING-024) |
| Chapter markup | the same sanitized XHTML body as in the EPUB, carrying stable `data-section-id`; the reader parses the EPUB itself (D-28) |

## Validation gate (audit)

The in-process audit must pass before the artifact becomes `built`; otherwise `audit_failed`, a `BuildFailed` review item and no publish:

1. ZIP structure; XML well-formedness of every XHTML, OPF, nav and NCX.
2. Manifest, spine and files consistent; spine order equals tree leaves; nav links equal TOC-page links equal the tree; NCX equals nav.
3. All referenced images and fonts present; no external URLs; filename safety; no blank page; no empty chapter above the single configured threshold; every internal href resolves.
4. Cover glyph coverage: any `.notdef` glyph aborts the build (no tofu, INV-ING-027).

5. `epubcheck` reports 0 errors (REQ-ING-026), run inside the ingestion worker before publish (D-47). The worker image therefore includes a Java runtime and epubcheck (a new system package, approved in the dependency batch at P1, see [dependency policy](../../../04-architecture/dependency-policy.md)). CI also runs it over gold outputs. A second CI build must be byte-identical.

## Cover

1. A source cover image is used when it decodes and meets the minimum size (otherwise flagged); format normalized, original hash kept.
2. Otherwise a portrait cover (2:3) with title and author is generated with the embedded Bengali font and a text shaper, contrast at least 4.5:1, series line if present. Any shaping or rasterisation crate needs owner approval (dependency policy); the generated-cover method is therefore an open item (reported to the owner, not decided here).

## Preview

A `preview` HTML asset built from the allow-list: cover reference, metadata, summary, TOC and the first N characters of the first chapter cut at a paragraph boundary. Catalog re-sanitizes it on intake.

## Output and hand-off

Written to `/data/ingestion/build/`, recorded in `build_artifacts` with `build_hash` (the catalog `Idempotency-Key`). Only the `publish` job sends it, and only when the state is `built`.

## As built (`crates/domain-builders`, 2026-11-29)

Pure crate. `nav_xhtml(&Navigation, &NavMeta)` writes the EPUB 3 navigation document (`epub:type="toc"` with the nested list of every entry of the navigation, hidden `landmarks` pointing at the first page) and `ncx(&Navigation, &NavMeta)` the NCX (nested `navPoint`s with the navigation's `playOrder`, `dtb:depth` the deepest entry); both are rendered from the same `Navigation` value, nested by the same rule (an entry never more than one level below the one before it), so they list the same pages in the same order. `page_href(section_id)` is `text/<section id>.xhtml`, a function of the id alone. All text and attribute values pass `escape` (XML 1.0 characters only). `write_package(&[PackageFile])` writes the container with the `zip` crate (approved, `deflate-flate2-zlib-rs` only): `mimetype` first, stored, no extra field, then the given files in order, deflated at level 6, timestamp 1980-01-01, permissions 0644, so equal input gives equal bytes; paths must be safe (no empty, absolute, `..`, backslash or control characters, no repeats after case folding, not `mimetype`) and at most 10,000 files. `opf(&OpfMeta, &[ManifestItem], &[spine ids])` writes the package document (EPUB 3: `dc:identifier` `book-id`, title, language, creators and contributors with MARC roles `aut`, `trl`, `edt`, `com`, publisher, date, series as a collection with its position, a fixed `dcterms:modified` of the form `YYYY-MM-DDThh:mm:ssZ`, manifest with the `nav` and `cover-image` properties, spine with `toc="ncx"` when the manifest has an `ncx` item) and refuses a malformed timestamp or date, an empty language, repeated or malformed ids and an empty or dangling spine; `identifier(book, version)` is `urn:uuid:` and a version 5 UUID over the book id and `epub:<version id>`; `container_xml(path)` writes `META-INF/container.xml`. Pages (`pages.rs`): `title_page`, `book_info_page` (key-value lines in the order given), `contents_page` (body entries only, depth class), `chapter_page(style, (section id, title), blocks)` (carries `data-section-id`; the title is the page `h1`, or the first block when it is that same heading by `exact_key`; other headings shift one level down; block markup is the block's sanitized inline markup with `<br>` closed and `&nbsp;` written `&#160;`; list items are paragraphs with a depth class, an image block shows its alternative text until I-39 is fixed). Assembly (`assemble.rs`): `assemble(&BuildInput) -> Result<Vec<PackageFile>, BuildError>` makes every file of the package from the book's metadata, labels, tree, blocks, key-value info lines, optional cover (JPEG, PNG or WebP) and fonts: `META-INF/container.xml`, `OEBPS/content.opf`, `nav.xhtml`, `toc.ncx`, `style.css` (with `@font-face` rules for the given fonts, weight 700 when the file name says Bold), then the pages in spine order (cover, title, book information when there are lines, front slots, contents when the tree says so, body and back sections with blocks), then cover image and fonts; the spine is the page order, links between pages use the file name inside `text/`, a placed block that was not given is `BuildError::MissingBlock`. Dedication and unnamed front pages use the book's label as heading (my choice; an unnamed page should show none, README rule R6). Not built: the audit, the preview and the generated cover, image blocks (I-39). Tests: 4 more (`tests/package.rs`) 7 for the OPF (`tests/opf.rs`) 6 for the pages (`tests/pages.rs`) and 8 for the assembly (`tests/assemble.rs`). 5 tests (nav and NCX agree, nesting, escaping and well-formedness, determinism).

Well-formedness checker as built (`domain-builders::check_well_formed`, `wellformed.rs`, 2026-11-30, D-132): our own XML 1.0 checker, no XML crate in ingestion. It refuses with a `Reason` and the line and column (in characters): a character XML does not allow, a missing or misplaced root, tags that do not match, a bad or doubled attribute, an unquoted or `<`-bearing value, any entity but the five predefined ones (so `&nbsp;` is refused, as XHTML in an EPUB must be), a character reference to a character XML does not allow, `--` in a comment, `]]>` in text, an XML declaration that is not first, a DOCTYPE with an internal subset (no entity can be defined) and nesting deeper than 256 (my limit). A BOM, an XML declaration, comments, processing instructions, CDATA, a DOCTYPE without a subset, namespaced names and Bengali element names pass. It checks the grammar only: namespaces, ids, the manifest and links are the audit's later checks (2 and 3) and epubcheck's. Tests: 3 example tables, a bound test and 3 properties (any text gets a verdict, escaped text is well formed, a truncated document is refused) in `tests/wellformed.rs`, and every XML file `assemble` writes passes (`tests/assemble.rs`). Not built: the audit itself (checks 2 to 4 and the glue that runs them), and epubcheck's invocation in the worker.

Audit as built (`domain-builders::audit(&[PackageFile], &Navigation, AuditRules) -> Vec<Finding>`, `audit.rs` and `audit_links.rs`, 2026-11-30): reads the files as written, never the builder's intermediate values, and reports every finding with its `Check` kind, file and a short detail; it changes nothing. `parse_xml` (the checker's item list: start with attributes, end, text, references resolved) feeds it. Checks: `Name` (unsafe name: `..`, `.`, empty part, backslash, control character, over 255 bytes a part or 1,024 in all; or a repeat ignoring case); `WellFormed` (every `.xml`, `.xhtml`, `.opf`, `.ncx`; not UTF-8 counts); `Container` (`container.xml` names a package document that exists); `Manifest` (ids unique, every `href` names a file, every package file other than `mimetype`, the container and the package document is listed, exactly one `nav` item, the spine's `toc` names the NCX); `Spine` (every itemref is an XHTML item; the `s-<id>` pages are `Navigation::pages()` in order); `Nav` (the `toc` list's links and their nesting equal the navigation, with the depths clamped as the writer does); `Ncx` (its `content` links and `navPoint` nesting equal the navigation document's); `Contents` (the contents page's links equal the body entries); `External` (any `href`, `src` or stylesheet `url()` or `@import` with a scheme or `//`); `Link` (an empty reference, no such file, or a fragment naming no id in an XML target; a path leaving the package); `BlankPage` (no text, heading or image) and `EmptyChapter` (a body or back page with fewer characters of text, headings not counted, than the one threshold `AuditRules::min_chapter_chars`; 0 turns it off; the threshold's value is TBD-P0). 15 tests in `tests/audit.rs` (a built package passes; one damaged package per check, found by that check) share the fixture of `tests/common`. It found a bug in its own NCX walker while it was written (the nesting never fell back), which the clean-package test caught. Not built: ZIP structure and `mimetype` rules of check 1 (the writer guarantees them and `epub` intake checks them again; not re-read here), percent-decoding of references (none are written), fragments into targets that are not XML, check 4 (cover glyph coverage, with the generated cover, D-135), the epubcheck run in the worker, and the glue that turns findings into `audit_failed` and a `BuildFailed` review item.

epubcheck as built (2026-12-01): the builder's own output passes the real epubcheck 5.4.0: `domain-builders/tests/epubcheck.rs` writes what `assemble` returns (with and without a cover image and a font) through `write_package` and runs `java -jar epubcheck.jar` on it (0 errors). `svc-ingestion::epubcheck::Checker {java, jar, heap_mb, timeout}.check(epub, work) -> Verdict {Passed, Failed {exit, report}, TimedOut}` is the worker's call (the `build` executor is not built yet and will run it after the in-process audit): the process gets `-Xmx<heap_mb>m`, its output goes to a file in the work directory (read back, at most 16 KiB, never a pipe that could fill), and it is killed at the time limit; Java that cannot be started is `RunError::Start`, an error of the run and not a verdict on the book. 4 tests in `crates/svc-ingestion/tests/epubcheck.rs` (a valid package passes, one whose manifest names a missing file fails with `ERROR` in the report, a stand-in `java` that never ends is killed in under 10 s, a missing `java` is an error); the ignored ones need Java and `tools/epubcheck-5.4.0` (the jar is `ELIBRARY_EPUBCHECK_JAR` or the repository's), and gate Q4 runs them with the other ignored tests, so a machine without them fails Q4. Not built: the `ELIBRARY_EPUBCHECK_JAR` and heap settings in `platform-config` (the executor reads them), parsing the report into review items.


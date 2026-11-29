# reader - the reading copy

Status: DRAFT (pipeline per ADR-0023; CSS and text-layer policies decided, D-126 and D-127)

A reading copy is the derived, sanitized, whole-book form of one EPUB version. It is regenerable from catalog, so it is not backed up (D-33).

## Pipeline (REQ-RDR-001, 002; INV-RDR-001, 002)

1. **Fetch.** Stream `GET /internal/books/{id}/versions/{version_id}/epub` from catalog into a bounded temporary file (size cap 50 MiB). Verify sha256 against the event's `epub_sha256`.
2. **Unpack safely.** Open the ZIP with limits (entry count, expanded size, ratio); reject path traversal, absolute paths and duplicate names; read `META-INF/container.xml`, the OPF, the spine, manifest and the navigation (EPUB 3 nav document, else NCX).
3. **Sections.** Each spine XHTML document becomes a section. `section_id` is derived from the version-independent source identity: UUIDv5 over the book id and the normalized spine item path (ADR-0015), not the ordinal position, so it survives rebuilds that keep file names.
4. **Sanitize** every XHTML document into `SafeHtml` ([below](#sanitizer)).
5. **Rewrite links.** Internal hrefs become `#section:<section_id>[#fragment]`; image, font and CSS references become package resource ids; any other scheme is removed (external navigation is dropped to plain text, or an inert marked link, as a presentation choice in web).
6. **Resources.** Images (JPEG, PNG, GIF, WebP, SVG only after sanitization or rasterization policy), fonts (WOFF, WOFF2, OpenType, TrueType) and reduced CSS are stored with media type verified by bytes and sha256.
7. **Text layer.** For each section compute the text layer used by anchors and in-book search ([anchors](anchors.md)).
8. **Write the package** atomically (temp file, fsync, rename), compute `content_hash`, then in one transaction mark the copy Ready and replace the previous Ready copy.

Determinism: output is a pure function of the EPUB bytes and `parser_version` (stable ordering, no timestamps or random ids in the package); two runs are byte-identical. A parser change bumps `parser_version` and triggers rebuilds of Ready copies in the background.

## Sanitizer (REQ-RDR-003; INV-RDR-003)

- Allow-list of elements (structural text, headings, lists, tables, `img`, `figure`, `a`, `span`, `div`, `blockquote`, `ruby`, `sup`/`sub`, `br`, `hr`) and of attributes per element (`href` on `a`, `src` and `alt` on `img`, `lang`, `dir`, `id`, `class`, `epub:type` mapped to `data-` attributes). Everything else is dropped; unknown elements are unwrapped keeping their text.
- Removed outright: `script`, `style` blocks, `iframe`, `object`, `embed`, `form`, `link`, `meta`, `base`, `audio`/`video` sources, all `on*` handlers, `srcset` and `xlink:href` to external hosts, `javascript:`, `data:` (except package images already rewritten) and unknown URL schemes.
- No external loads: every `src` and `href` ends up as a package resource id or an in-book anchor.
- Output is serialized by the sanitizer, never by string concatenation of input; the sanitizer is idempotent (`sanitize(sanitize(x)) = sanitize(x)`) and returns `SafeHtml`, the only type the package writer takes.
- Parsing is bounded (depth, node count, attribute length) so hostile input fails the build, never panics or exhausts memory (a 64 MiB per-request allocation guard applies).

### The reading profile as built (`domain-html::sanitize_reading`, 2026-11-29)

- Elements: the allow-list above plus `p`, `dl`/`dt`/`dd`, `pre`, `code`, `u`, `s`, `small`, `mark`, `q`, `abbr`, `bdi`/`bdo`, `figcaption`, `colgroup`/`col` and the sectioning elements `section`, `article`, `aside`, `main`; other elements are unwrapped keeping their text. Attributes: `lang`, `dir` (`ltr`, `rtl`, `auto`), `id`, `class`, `style` on every element; `href` on `a`; `src`, `alt` on `img`; `colspan`, `rowspan` on cells; `span` on `col` and `colgroup`.
- Narrowed values: an `id` starts with a letter and uses letters, digits, `_ - . :` (128 characters at most); a class token is the same without `:` (64 at most); `lang` is a BCP 47 shape; spans are 1 to 4 digits. `style` keeps only `text-align`, `font-style`, `font-weight`, `text-indent` and `margin-top/right/bottom/left` (lengths `0`, or up to 3 digits and a fraction in `em`, `rem` or `%`), written in one canonical form; `!important`, other properties, other units and every URL are dropped (D-126).
- Links go through a `LinkMap` supplied by the reader: only relative references reach it, every absolute URL (`https:`, `mailto:`, `javascript:`, `data:`) is dropped by the sanitizer itself. The reader's map answers `#section:<section_id>[#fragment]` for another spine document, `#resource:<sha256>` for a package resource, and keeps `#fragment` inside a section; anything else is dropped. A map must return its own answers unchanged, which is what makes the profile idempotent.
- `epub:type` is not carried over yet (the spec maps it to `data-` attributes; nothing uses it so far). Ids are not namespaced per section: web must render each chapter in its own scope. A section over 8 MiB is refused (`MAX_SECTION_BYTES`, provisional).

### Sections and resources as built (`svc_reader::sections::build_body`, 2026-11-29)

- Every spine document (first occurrence of each path) is read (8 MiB at most), must be UTF-8 (else `parse_error`), reduced to the inside of `<body>` (a document with no body is taken whole), self-closing non-void elements such as `<a id="x"/>` are written out before sanitizing, and the result goes through `sanitize_reading` with the reader's links. Section id: UUIDv5 over the book id and the archive path.
- Images come from manifest items of type `image/*`: read by manifest path (10 MiB each, 64 MiB together, else `package_too_large`), media type from the bytes (JPEG, PNG, GIF, WebP), id the SHA-256 of the bytes, identical bytes stored once. A missing, oversized or unrecognised image is skipped and the reference to it is dropped; SVG is skipped until decided. Only images that a section refers to are kept.
- Link forms: `#fragment`, `#section:<section_id>[#fragment]`, `#resource:<sha256>`; any reference that names nothing of this book is dropped.

### The package file as built (`svc_reader::package`, 2026-11-29)

One JSON file per copy at `<ELIBRARY_READER_PACKAGE_ROOT>/<book_id>/<version_id>.json` (volume `reader-files`), keys in a fixed order, no timestamps: `book_id`, `version_id`, `parser_version`, `manifest` (`title`, `language`, `direction`, `sections[{id, title, html_bytes, text_utf16}]`), `toc` (`title`, `section_id`, `fragment`, `depth`), `chapters[{id, title, html}]`, `resources[{id, media_type, sha256, data}]` with base64 data. The text layer is not stored; it is recomputed from `html`. `content_hash` is the SHA-256 of the file. The Ready transition and the replacement of the previous Ready copy are one transaction under a per-book advisory lock; a build that finishes after a newer copy of the book is Ready is withdrawn instead.

## Package contract (REQ-RDR-008, 025)

One response, shape in the [HTTP contract](../../07-contracts/http/reader.md): `{book_id, version_id, parser_version, manifest, toc, chapters[{id, title, html}], resources[{id, media_type, sha256, data}]}`. Served only after identity verification with redemption; `private, no-store`, nosniff and a CSP that forbids script and external loads. No per-chapter route, no EPUB route.

## Rendering contract with web

Web renders the package with its own renderer (REQ-RDR-020, 021, 022). Theming uses CSS variables on the container; web never forces `!important` colours on book content. Publisher CSS policy (proposal): external and embedded stylesheets are not kept; a reduced inline-style allow-list (text alignment, indent, weight, style, margins, in relative units) is retained. Fonts embedded in the EPUB are not packaged: without publisher CSS (D-126) nothing could reference them (I-38), so web provides Bengali-tuned defaults.

## Decided items (owner, 2026-11-29)

1. **CSS policy (D-126):** stylesheets are dropped; the inline-style allow-list above is kept.
2. **Text layer (D-127):** as defined in the proposal: text nodes in document order, NFC, one newline per `<br>` and block boundary, UTF-16 offsets; the cross-implementation fixture test (TST-RDR-025) is required.

### The text layer as built (`svc_reader::text_layer`, 2026-11-29)

1. Walk the sanitized section in document order and append every text node as it stands (character references decoded, whitespace untouched, no collapsing).
2. `<br>` appends one newline.
3. The start and the end of a block element append one newline, unless the layer is empty or already ends with a newline. Blocks: `p div h1-h6 ul ol li dl dt dd blockquote pre figure figcaption table caption thead tbody tfoot tr td th hr section article aside main colgroup col address details summary header footer nav fieldset legend`; `img`, `a`, `span` and the inline elements are not blocks.
4. NFC is applied once to the whole result, after the walk.
5. Offsets are UTF-16 code units of that result.

The fixtures in `crates/svc-reader/tests/fixtures/text-layer.json` (Bengali, a combining mark in the next element, ZWJ and ZWNJ, surrogate pairs, entities, tables) were produced by an independent Python implementation; the Rust code passes them, and the web renderer must pass the same file (TST-RDR-025, still open on the web side).

## Open items (not decided here)

1. Package size bound and per-section size bound (limits rows to be added).
2. Whether image-based SVG is allowed (rasterize or drop).

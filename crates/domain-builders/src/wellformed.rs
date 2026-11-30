//! XML well-formedness for the audit (builder README, "Validation gate" 1; D-132): every XHTML,
//! OPF, nav and NCX file of a package must parse as XML 1.0. This is our own checker, not a
//! crate: it reads a UTF-8 text and refuses anything the XML 1.0 grammar refuses, plus two
//! things an EPUB never needs, a DTD internal subset (so no entity can be defined) and nesting
//! deeper than [`MAX_DEPTH`]. Only the five predefined entities and numeric references resolve.
//!
//! It checks the grammar, not meaning: namespaces, IDs and schemas are the audit's later checks
//! and epubcheck's.

use std::collections::BTreeSet;

/// Deepest element nesting accepted (my limit, not in the limits table).
pub const MAX_DEPTH: usize = 256;

/// Why a text is not well formed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Reason {
    #[error("a character XML does not allow")]
    BadCharacter,
    #[error("unexpected end of the text")]
    UnexpectedEnd,
    #[error("a name was expected")]
    ExpectedName,
    #[error("unexpected character")]
    Unexpected,
    #[error("an attribute value is not quoted or contains `<`")]
    BadAttributeValue,
    #[error("an attribute is given twice")]
    DuplicateAttribute,
    #[error("the closing tag does not match the open element")]
    MismatchedTag,
    #[error("an entity other than the five predefined ones")]
    UndefinedEntity,
    #[error("a character reference to a character XML does not allow")]
    BadCharacterReference,
    #[error("`--` inside a comment")]
    BadComment,
    #[error("`]]>` in text")]
    CdataEnd,
    #[error("a DOCTYPE with an internal subset")]
    InternalSubset,
    #[error("an XML declaration that is not first")]
    MisplacedDeclaration,
    #[error("no root element, or more than one")]
    RootElement,
    #[error("elements nested deeper than {MAX_DEPTH}")]
    TooDeep,
}

/// A refusal with the place it was found (1-based line and column, in characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{reason} (line {line}, column {column})")]
pub struct WellFormedError {
    pub reason: Reason,
    pub line: usize,
    pub column: usize,
}

/// One piece of a document, in order: what the audit reads (names and attribute values with
/// their references resolved, text with its references resolved; comments, instructions and the
/// declaration are not items).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Start {
        name: String,
        attributes: Vec<(String, String)>,
    },
    End,
    Text(String),
}

/// Checks that `text` is a well-formed XML 1.0 document.
///
/// # Errors
/// The first [`Reason`] found, with its line and column.
pub fn check(text: &str) -> Result<(), WellFormedError> {
    parse(text).map(drop)
}

/// The items of a well-formed document.
///
/// # Errors
/// The first [`Reason`] found, with its line and column.
pub fn parse(text: &str) -> Result<Vec<Item>, WellFormedError> {
    let mut parser = Parser {
        text,
        pos: 0,
        open: Vec::new(),
        items: Vec::new(),
    };
    document(&mut parser).map_err(|(reason, at)| place(text, at, reason))?;
    Ok(parser.items)
}

/// Resolves the references of a text that was already checked: the five names and numbers.
fn decode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, tail) = after.split_once(';').unwrap_or((after, ""));
        out.extend(reference_char(name));
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn reference_char(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix('x') {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => number.parse(),
            };
            char::from_u32(code.ok()?)
        }
    }
}

type Fail = (Reason, usize);
type Step<T = ()> = Result<T, Fail>;

fn place(text: &str, at: usize, reason: Reason) -> WellFormedError {
    let before = &text[..at.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    WellFormedError {
        reason,
        line,
        column,
    }
}

fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn is_name_start(c: char) -> bool {
    matches!(c, ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
        | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
        | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_name_char(c: char) -> bool {
    is_name_start(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
    /// The names of the open elements, innermost last.
    open: Vec<&'a str>,
    items: Vec<Item>,
}

fn rest<'a>(p: &Parser<'a>) -> &'a str {
    &p.text[p.pos..]
}

fn peek(p: &Parser<'_>) -> Option<char> {
    rest(p).chars().next()
}

fn starts(p: &Parser<'_>, prefix: &str) -> bool {
    rest(p).starts_with(prefix)
}

fn fail<T>(p: &Parser<'_>, reason: Reason) -> Step<T> {
    Err((reason, p.pos))
}

fn eat(p: &mut Parser<'_>, prefix: &str) -> bool {
    let found = starts(p, prefix);
    p.pos += prefix.len() * usize::from(found);
    found
}

fn expect(p: &mut Parser<'_>, prefix: &str) -> Step {
    if eat(p, prefix) {
        Ok(())
    } else if rest(p).is_empty() {
        fail(p, Reason::UnexpectedEnd)
    } else {
        fail(p, Reason::Unexpected)
    }
}

fn skip_space(p: &mut Parser<'_>) -> bool {
    let rest = rest(p);
    let trimmed = rest.trim_start_matches(is_space);
    p.pos += rest.len() - trimmed.len();
    trimmed.len() != rest.len()
}

fn read_name<'a>(p: &mut Parser<'a>) -> Step<&'a str> {
    let rest = rest(p);
    let mut chars = rest.char_indices();
    match chars.next() {
        Some((_, c)) if is_name_start(c) => {}
        Some(_) => return fail(p, Reason::ExpectedName),
        None => return fail(p, Reason::UnexpectedEnd),
    }
    let end = chars
        .find(|&(_, c)| !is_name_char(c))
        .map_or(rest.len(), |(i, _)| i);
    p.pos += end;
    Ok(&rest[..end])
}

/// The text up to `end`, which is consumed; the end of the text first is an error.
fn until<'a>(p: &mut Parser<'a>, end: &str) -> Step<&'a str> {
    let rest = rest(p);
    let Some(at) = rest.find(end) else {
        p.pos = p.text.len();
        return fail(p, Reason::UnexpectedEnd);
    };
    p.pos += at + end.len();
    Ok(&rest[..at])
}

fn document(p: &mut Parser<'_>) -> Step {
    if let Some(bad) = p.text.char_indices().find(|&(_, c)| !is_xml_char(c)) {
        return Err((Reason::BadCharacter, bad.0));
    }
    eat(p, "\u{FEFF}");
    if starts(p, "<?xml") && rest(p)[5..].starts_with(is_space) {
        until(p, "?>")?;
    }
    misc(p)?;
    if starts(p, "<!DOCTYPE") {
        doctype(p)?;
        misc(p)?;
    }
    if !starts(p, "<") || starts(p, "</") {
        return fail(p, Reason::RootElement);
    }
    element(p)?;
    misc(p)?;
    if rest(p).is_empty() {
        Ok(())
    } else {
        fail(p, Reason::RootElement)
    }
}

/// Whitespace, comments and processing instructions.
fn misc(p: &mut Parser<'_>) -> Step {
    while misc_item(p)? {}
    Ok(())
}

/// Skips whitespace and one comment or instruction; whether there was one.
fn misc_item(p: &mut Parser<'_>) -> Step<bool> {
    skip_space(p);
    if starts(p, "<!--") {
        comment(p).map(|()| true)
    } else if starts(p, "<?") {
        instruction(p).map(|()| true)
    } else {
        Ok(false)
    }
}

fn comment(p: &mut Parser<'_>) -> Step {
    expect(p, "<!--")?;
    let body = until(p, "-->")?;
    if body.contains("--") || body.ends_with('-') {
        p.pos -= 3;
        return fail(p, Reason::BadComment);
    }
    Ok(())
}

fn instruction(p: &mut Parser<'_>) -> Step {
    expect(p, "<?")?;
    let target = read_name(p)?;
    if target.eq_ignore_ascii_case("xml") {
        return fail(p, Reason::MisplacedDeclaration);
    }
    until(p, "?>").map(drop)
}

/// `<!DOCTYPE name ExternalID?>`: quoted literals are skipped whole and a `[` is refused.
fn doctype(p: &mut Parser<'_>) -> Step {
    expect(p, "<!DOCTYPE")?;
    while !doctype_item(p)? {}
    expect(p, ">")
}

/// One character or literal of a DOCTYPE; whether the closing `>` is next.
fn doctype_item(p: &mut Parser<'_>) -> Step<bool> {
    match peek(p) {
        None => fail(p, Reason::UnexpectedEnd),
        Some('>') => Ok(true),
        Some('[') => fail(p, Reason::InternalSubset),
        Some(quote @ ('"' | '\'')) => literal(p, quote).map(|()| false),
        Some(c) => {
            p.pos += c.len_utf8();
            Ok(false)
        }
    }
}

fn literal(p: &mut Parser<'_>, quote: char) -> Step {
    p.pos += 1;
    until(p, &quote.to_string()).map(drop)
}

fn element(p: &mut Parser<'_>) -> Step {
    start_tag(p)?;
    while !p.open.is_empty() {
        content_item(p)?;
    }
    Ok(())
}

/// One piece of content of the innermost open element.
fn content_item(p: &mut Parser<'_>) -> Step {
    if starts(p, "</") {
        end_tag(p)
    } else if starts(p, "<!--") {
        comment(p)
    } else if starts(p, "<![CDATA[") {
        p.pos += "<![CDATA[".len();
        let body = until(p, "]]>")?;
        p.items.push(Item::Text(body.to_owned()));
        Ok(())
    } else if starts(p, "<?") {
        instruction(p)
    } else if starts(p, "<") {
        start_tag(p)
    } else if rest(p).is_empty() {
        fail(p, Reason::UnexpectedEnd)
    } else {
        char_data(p)
    }
}

fn start_tag(p: &mut Parser<'_>) -> Step {
    expect(p, "<")?;
    let name = read_name(p)?;
    let mut seen = BTreeSet::new();
    let mut attributes = Vec::new();
    let mut ended = None;
    while ended.is_none() {
        ended = tag_part(p, &mut seen, &mut attributes)?;
    }
    p.items.push(Item::Start {
        name: name.to_owned(),
        attributes,
    });
    if ended == Some(true) {
        return push(p, name);
    }
    p.items.push(Item::End);
    Ok(())
}

/// The next part of a start tag: one attribute (recorded; `None`) or the end of the tag
/// (`Some(true)` when the element stays open, `Some(false)` for `/>`).
fn tag_part<'a>(
    p: &mut Parser<'a>,
    seen: &mut BTreeSet<&'a str>,
    attributes: &mut Vec<(String, String)>,
) -> Step<Option<bool>> {
    let spaced = skip_space(p);
    if eat(p, "/>") {
        return Ok(Some(false));
    }
    if eat(p, ">") {
        return Ok(Some(true));
    }
    if !spaced {
        return fail(p, unexpected(p));
    }
    let attribute = read_name(p)?;
    if !seen.insert(attribute) {
        return fail(p, Reason::DuplicateAttribute);
    }
    let value = attribute_value(p)?;
    attributes.push((attribute.to_owned(), decode(value)));
    Ok(None)
}

/// What stands in the way: the end of the text, or a character that does not belong.
fn unexpected(p: &Parser<'_>) -> Reason {
    if rest(p).is_empty() {
        Reason::UnexpectedEnd
    } else {
        Reason::Unexpected
    }
}

fn push<'a>(p: &mut Parser<'a>, name: &'a str) -> Step {
    if p.open.len() >= MAX_DEPTH {
        return fail(p, Reason::TooDeep);
    }
    p.open.push(name);
    Ok(())
}

fn end_tag(p: &mut Parser<'_>) -> Step {
    expect(p, "</")?;
    let name = read_name(p)?;
    skip_space(p);
    expect(p, ">")?;
    if p.open.pop() == Some(name) {
        p.items.push(Item::End);
        Ok(())
    } else {
        fail(p, Reason::MismatchedTag)
    }
}

fn attribute_value<'a>(p: &mut Parser<'a>) -> Step<&'a str> {
    skip_space(p);
    expect(p, "=")?;
    skip_space(p);
    let Some(quote @ ('"' | '\'')) = peek(p) else {
        return fail(p, Reason::BadAttributeValue);
    };
    p.pos += 1;
    let start = p.pos;
    while !value_part(p, quote)? {}
    let raw = &p.text[start..p.pos];
    p.pos += 1;
    Ok(raw)
}

/// One character or reference of an attribute value; whether the closing quote is next.
fn value_part(p: &mut Parser<'_>, quote: char) -> Step<bool> {
    match peek(p) {
        None => fail(p, Reason::UnexpectedEnd),
        Some(c) if c == quote => Ok(true),
        Some('<') => fail(p, Reason::BadAttributeValue),
        Some('&') => reference(p).map(|()| false),
        Some(c) => {
            p.pos += c.len_utf8();
            Ok(false)
        }
    }
}

/// Text up to the next `<`, with its references checked and `]]>` refused.
fn char_data(p: &mut Parser<'_>) -> Step {
    let start = p.pos;
    while let Some(c) = peek(p).filter(|&c| c != '<') {
        data_char(p, c)?;
    }
    let raw = &p.text[start..p.pos];
    p.items.push(Item::Text(decode(raw)));
    Ok(())
}

fn data_char(p: &mut Parser<'_>, c: char) -> Step {
    if c == '&' {
        reference(p)
    } else if starts(p, "]]>") {
        fail(p, Reason::CdataEnd)
    } else {
        p.pos += c.len_utf8();
        Ok(())
    }
}

/// `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&#N;` or `&#xH;`.
fn reference(p: &mut Parser<'_>) -> Step {
    expect(p, "&")?;
    if eat(p, "#") {
        return character_reference(p);
    }
    let at = p.pos;
    let name = read_name(p)?;
    expect(p, ";")?;
    if matches!(name, "amp" | "lt" | "gt" | "quot" | "apos") {
        Ok(())
    } else {
        Err((Reason::UndefinedEntity, at))
    }
}

fn character_reference(p: &mut Parser<'_>) -> Step {
    let at = p.pos;
    let radix = if eat(p, "x") { 16 } else { 10 };
    let digits = until(p, ";")?;
    let code = u32::from_str_radix(digits, radix)
        .ok()
        .filter(|_| digits.chars().all(|c| c.is_digit(radix)));
    match code.and_then(char::from_u32) {
        Some(c) if is_xml_char(c) => Ok(()),
        _ => Err((Reason::BadCharacterReference, at)),
    }
}

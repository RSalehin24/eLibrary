//! Reading the query string of the list routes: pairs, percent-decoding, keyset cursors and
//! closed value lists. Shared so every list route refuses the same things the same way.

use uuid::Uuid;

use crate::reply::Failure;

/// The `name=value` pairs of a raw query string; a name without `=` has an empty value.
pub(crate) fn pairs(raw: Option<&str>) -> impl Iterator<Item = (&str, &str)> {
    raw.unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
}

/// A UUID value of the named field.
pub(crate) fn uuid(value: &str, field: &'static str) -> Result<Uuid, Failure> {
    Uuid::parse_str(value).map_err(|_| Failure::Invalid(field))
}

/// A non-empty text of at most `max` bytes.
pub(crate) fn text(value: &str, (field, max): (&'static str, usize)) -> Result<String, Failure> {
    if value.is_empty() || value.len() > max {
        Err(Failure::Invalid(field))
    } else {
        Ok(value.to_owned())
    }
}

/// `limit` as a number within `1..=max`.
pub(crate) fn limit(value: &str, max: i64) -> Result<i64, Failure> {
    let number: i64 = value.parse().map_err(|_| Failure::Invalid("limit"))?;
    if (1..=max).contains(&number) {
        Ok(number)
    } else {
        Err(Failure::Invalid("limit"))
    }
}

pub(crate) fn known(value: &str, list: &[&str], field: &'static str) -> Result<String, Failure> {
    list.contains(&value)
        .then(|| value.to_owned())
        .ok_or(Failure::Invalid(field))
}

pub(crate) fn cursor(text: &str) -> Option<(i64, Uuid)> {
    let (micros, id) = text.split_once('_')?;
    Some((micros.parse().ok()?, Uuid::parse_str(id).ok()?))
}

fn hex_byte(high: u8, low: u8) -> Option<u8> {
    let text = std::str::from_utf8(&[high, low]).ok()?.to_owned();
    u8::from_str_radix(&text, 16).ok()
}

/// The text of a query value: `+` is a space and `%XX` a byte; anything else is itself.
pub(crate) fn decode(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.bytes();
    while let Some(b) = rest.next() {
        let byte = match b {
            b'+' => b' ',
            b'%' => hex_byte(rest.next()?, rest.next()?)?,
            other => other,
        };
        bytes.push(byte);
    }
    String::from_utf8(bytes).ok()
}

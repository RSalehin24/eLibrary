//! Percent-decoding of one query value (`+` is a space, `%XX` a byte).

fn hex_byte(high: u8, low: u8) -> Option<u8> {
    let text = std::str::from_utf8(&[high, low]).ok()?.to_owned();
    u8::from_str_radix(&text, 16).ok()
}

/// The text of a query value; `None` for a bad escape or bytes that are not UTF-8.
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

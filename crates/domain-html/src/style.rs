//! The inline-style allow-list of the reading profile (D-126): text alignment, indent, weight,
//! style and margins in relative units. Everything else, `!important` included, is dropped, and
//! the kept declarations are written in one canonical form so cleaning twice changes nothing.

/// Longest accepted number, in characters (sign and dot included).
const MAX_NUMBER: usize = 8;

/// The cleaned declarations of a `style` attribute; `None` when nothing survives.
pub(crate) fn clean(value: &str) -> Option<String> {
    let kept: Vec<String> = value.split(';').filter_map(declaration).collect();
    (!kept.is_empty()).then(|| kept.join(";"))
}

fn declaration(text: &str) -> Option<String> {
    let (property, raw) = text.split_once(':')?;
    let property = property.trim().to_ascii_lowercase();
    let value = raw.trim().to_ascii_lowercase();
    let allowed = match property.as_str() {
        "text-align" => one_of(
            &value,
            &["left", "right", "center", "justify", "start", "end"],
        ),
        "font-style" => one_of(&value, &["normal", "italic", "oblique"]),
        "font-weight" => weight(&value),
        "text-indent" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
            length(&value)
        }
        _ => false,
    };
    allowed.then(|| format!("{property}:{value}"))
}

fn one_of(value: &str, words: &[&str]) -> bool {
    words.contains(&value)
}

fn weight(value: &str) -> bool {
    one_of(
        value,
        &[
            "normal", "bold", "100", "200", "300", "400", "500", "600", "700", "800", "900",
        ],
    )
}

/// `0`, or a number followed by `em`, `rem` or `%`.
fn length(value: &str) -> bool {
    if value == "0" {
        return true;
    }
    let number = ["rem", "em", "%"]
        .iter()
        .find_map(|unit| value.strip_suffix(unit));
    number.is_some_and(is_number)
}

/// An optionally signed decimal such as `-1.5` or `2`, at most 3 digits before the dot.
fn is_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, "0"));
    text.len() <= MAX_NUMBER
        && (1..=3).contains(&whole.len())
        && !fraction.is_empty()
        && whole.bytes().all(|byte| byte.is_ascii_digit())
        && fraction.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_listed_properties_in_canonical_form() {
        assert_eq!(
            clean(" Text-Align : CENTER ; margin-left:1.5em;font-weight: bold"),
            Some("text-align:center;margin-left:1.5em;font-weight:bold".to_owned())
        );
        assert_eq!(
            clean("text-indent:-1em"),
            Some("text-indent:-1em".to_owned())
        );
        assert_eq!(clean("margin-top:0"), Some("margin-top:0".to_owned()));
    }

    #[test]
    fn drops_everything_else() {
        let rejected = [
            "color:red",
            "position:fixed",
            "background:url(https://e.example/x)",
            "text-align:center !important",
            "margin-left:10px",
            "margin-left:1e9em",
            "margin-left:9999em",
            "margin-left:.5em",
            "margin-left:1.em",
            "margin-left:--1em",
            "font-weight:expression(alert(1))",
            "text-align",
            "",
        ];
        assert!(rejected.iter().all(|value| clean(value).is_none()));
    }

    #[test]
    fn cleaning_twice_changes_nothing() {
        let once = clean("TEXT-ALIGN:Left;;margin-left:2em;color:red").unwrap_or_default();
        assert_eq!(clean(&once), Some(once));
    }
}

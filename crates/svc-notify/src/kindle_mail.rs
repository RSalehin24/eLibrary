//! The Kindle mail text (template `kindle_cover_note`, bn and en) and the attachment name. The
//! note names neither the book nor the account: Amazon reads the title from the file itself.

use crate::transport::KindleMail;

struct Note {
    subject: &'static str,
    text: &'static str,
}

const EN: Note = Note {
    subject: "A book from your library",
    text: "The book you asked for is attached. It will appear in your Kindle library shortly.\n",
};

const BN: Note = Note {
    subject: "আপনার লাইব্রেরি থেকে একটি বই",
    text: "আপনার অনুরোধ করা বইটি সংযুক্ত আছে। কিছুক্ষণের মধ্যেই এটি আপনার Kindle লাইব্রেরিতে দেখা যাবে।\n",
};

/// What a Kindle mail is made from.
pub struct Parts<'a> {
    pub to: &'a str,
    pub language: &'a str,
    pub slug: &'a str,
}

/// The mail for `parts` with `epub` attached, or `None` for an unknown language.
#[must_use]
pub fn render(parts: &Parts<'_>, epub: Vec<u8>) -> Option<KindleMail> {
    let note = match parts.language {
        "en" => &EN,
        "bn" => &BN,
        _ => return None,
    };
    Some(KindleMail {
        to: parts.to.to_owned(),
        subject: note.subject.to_owned(),
        text: note.text.to_owned(),
        filename: filename(parts.slug),
        epub,
    })
}

/// `<slug>.epub` for a plain ASCII slug, else `book.epub`, so a relay never sees a name it
/// could mangle.
#[must_use]
pub fn filename(slug: &str) -> String {
    let plain = !slug.is_empty()
        && slug.len() <= 100
        && slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if plain {
        format!("{slug}.epub")
    } else {
        "book.epub".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts<'a>(language: &'a str, slug: &'a str) -> Parts<'a> {
        Parts {
            to: "me@kindle.com",
            language,
            slug,
        }
    }

    #[test]
    fn both_languages_render_and_others_do_not() {
        assert!(render(&parts("en", "a-book"), vec![1]).is_some());
        assert!(render(&parts("bn", "a-book"), vec![1]).is_some());
        assert!(render(&parts("fr", "a-book"), vec![1]).is_none());
    }

    #[test]
    fn the_note_carries_neither_address_nor_slug() {
        let mail = render(&parts("en", "secret-slug"), vec![1]);
        let shown = mail.map(|m| format!("{} {}", m.subject, m.text));
        assert!(shown.is_some_and(|text| !text.contains("kindle.com") && !text.contains("secret")));
    }

    #[test]
    fn file_names_are_plain_or_fall_back() {
        assert_eq!(filename("a-book_2"), "a-book_2.epub");
        assert_eq!(filename("বই"), "book.epub");
        assert_eq!(filename(""), "book.epub");
        assert_eq!(filename("a/b"), "book.epub");
        assert_eq!(filename(&"x".repeat(101)), "book.epub");
    }

    #[test]
    fn debug_hides_address_and_file() {
        let mail = render(&parts("en", "a"), vec![1, 2, 3]);
        let shown = format!("{mail:?}");
        assert!(!shown.contains("kindle.com") && shown.contains("attachment_bytes"));
    }
}

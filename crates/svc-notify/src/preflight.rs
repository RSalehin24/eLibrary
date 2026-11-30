//! The pure checks of a Kindle delivery (REQ-NTF-006, INV-NTF-006): which address, whether the
//! file is an EPUB, whether the finished mail fits the limit, whether our sender is approved.
//! No IO; every refusal is a typed [`Reason`] and is never retried.

use std::str::FromStr;

use lettre::Address;

/// Largest finished mail (headers, note and the encoded attachment) we send: 50 MB, counted in
/// decimal megabytes so Amazon's limit is never exceeded. Provisional until the P0 baseline.
pub const MAIL_LIMIT_BYTES: u64 = 50_000_000;

/// What the finished mail needs beyond the encoded file: headers, note, boundaries.
const MAIL_OVERHEAD_BYTES: u64 = 8 * 1024;

/// Characters of one base64 line in a mail body.
const BASE64_LINE: u64 = 76;

/// A typed refusal; the names are the contract's reasons (catalog's status report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    UnsupportedFormat,
    TooLarge,
    NoAddress,
    SenderNotApproved,
    SmtpFailed,
}

impl Reason {
    /// The contract name, as stored and reported.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedFormat => "unsupported_format",
            Self::TooLarge => "too_large",
            Self::NoAddress => "no_address",
            Self::SenderNotApproved => "sender_not_approved",
            Self::SmtpFailed => "smtp_failed",
        }
    }
}

impl Reason {
    /// The reason stored under `name`, if it is one of the contract names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::UnsupportedFormat,
            Self::TooLarge,
            Self::NoAddress,
            Self::SenderNotApproved,
            Self::SmtpFailed,
        ]
        .into_iter()
        .find(|reason| reason.as_str() == name)
    }
}

/// The address at `index` when there is one and it is a valid mail address.
///
/// # Errors
/// [`Reason::NoAddress`] for an index past the list or an address that does not parse.
pub fn address_at(addresses: &[String], index: i32) -> Result<&str, Reason> {
    let index = usize::try_from(index).map_err(|_| Reason::NoAddress)?;
    let found = addresses.get(index).ok_or(Reason::NoAddress)?;
    Address::from_str(found).map_err(|_| Reason::NoAddress)?;
    Ok(found.as_str())
}

/// Our sender must be on the owner's approved list before we send (config says so).
///
/// # Errors
/// [`Reason::SenderNotApproved`] when the approval was not confirmed.
pub const fn sender_approved(confirmed: bool) -> Result<(), Reason> {
    if confirmed {
        Ok(())
    } else {
        Err(Reason::SenderNotApproved)
    }
}

/// The size of the finished mail for a file of `file_bytes`: base64 with 76-character lines,
/// plus a fixed allowance for headers and the note.
#[must_use]
pub fn mail_size(file_bytes: u64) -> u64 {
    let encoded = file_bytes.div_ceil(3).saturating_mul(4);
    let breaks = encoded.div_ceil(BASE64_LINE).saturating_mul(2);
    encoded
        .saturating_add(breaks)
        .saturating_add(MAIL_OVERHEAD_BYTES)
}

/// The file must be a ZIP container (an EPUB is one) and the finished mail must fit.
///
/// # Errors
/// [`Reason::UnsupportedFormat`] for bytes that do not start like a ZIP; [`Reason::TooLarge`]
/// when the finished mail would exceed [`MAIL_LIMIT_BYTES`].
pub fn check_file(epub: &[u8]) -> Result<(), Reason> {
    if !epub.starts_with(b"PK\x03\x04") {
        return Err(Reason::UnsupportedFormat);
    }
    let length = u64::try_from(epub.len()).unwrap_or(u64::MAX);
    if mail_size(length) > MAIL_LIMIT_BYTES {
        return Err(Reason::TooLarge);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addresses() -> Vec<String> {
        vec!["me@kindle.com".to_owned(), "not an address".to_owned()]
    }

    #[test]
    fn picks_the_address_at_the_index() {
        assert_eq!(address_at(&addresses(), 0), Ok("me@kindle.com"));
    }

    #[test]
    fn missing_negative_and_malformed_addresses_are_no_address() {
        let list = addresses();
        assert_eq!(address_at(&list, 1), Err(Reason::NoAddress));
        assert_eq!(address_at(&list, 2), Err(Reason::NoAddress));
        assert_eq!(address_at(&list, -1), Err(Reason::NoAddress));
        assert_eq!(address_at(&[], 0), Err(Reason::NoAddress));
    }

    #[test]
    fn approval_is_required() {
        assert_eq!(sender_approved(true), Ok(()));
        assert_eq!(sender_approved(false), Err(Reason::SenderNotApproved));
    }

    fn epub_of(length: usize) -> Vec<u8> {
        let mut bytes = b"PK\x03\x04".to_vec();
        bytes.resize(length, 0);
        bytes
    }

    /// One step of a binary search: keep the bit when the file still fits.
    fn grow(known: u64, bit: u32) -> u64 {
        let next = known + (1_u64 << bit);
        known.max(next * u64::from(mail_size(next) <= MAIL_LIMIT_BYTES))
    }

    /// The largest file whose finished mail still fits.
    fn largest_fitting() -> usize {
        let found = (0..32_u32).rev().fold(0_u64, grow);
        usize::try_from(found).unwrap_or(0)
    }

    #[test]
    fn the_size_limit_holds_one_below_at_and_one_above() {
        let edge = largest_fitting();
        assert_eq!(check_file(&epub_of(edge - 1)), Ok(()));
        assert_eq!(check_file(&epub_of(edge)), Ok(()));
        assert_eq!(check_file(&epub_of(edge + 1)), Err(Reason::TooLarge));
    }

    #[test]
    fn a_file_that_is_not_a_zip_is_unsupported() {
        assert_eq!(check_file(b"%PDF-1.7"), Err(Reason::UnsupportedFormat));
        assert_eq!(check_file(b""), Err(Reason::UnsupportedFormat));
    }

    #[test]
    fn the_estimate_is_not_below_the_real_base64_length() {
        let lengths = [0_u64, 1, 2, 3, 75, 76, 77, 1_000_000];
        assert!(
            lengths
                .into_iter()
                .all(|n| mail_size(n) >= n.div_ceil(3) * 4 + MAIL_OVERHEAD_BYTES)
        );
    }

    #[test]
    fn names_round_trip() {
        let names = [
            "unsupported_format",
            "too_large",
            "no_address",
            "sender_not_approved",
            "smtp_failed",
        ];
        assert!(
            names
                .into_iter()
                .all(|name| Reason::parse(name).map(Reason::as_str) == Some(name))
        );
        assert_eq!(Reason::parse("other"), None);
    }

    #[test]
    fn reasons_use_the_contract_names() {
        let names = [
            Reason::UnsupportedFormat,
            Reason::TooLarge,
            Reason::NoAddress,
            Reason::SenderNotApproved,
            Reason::SmtpFailed,
        ]
        .map(Reason::as_str);
        assert_eq!(
            names,
            [
                "unsupported_format",
                "too_large",
                "no_address",
                "sender_not_approved",
                "smtp_failed"
            ]
        );
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    /// Valid and invalid address texts, in any order.
    fn address() -> impl Strategy<Value = String> {
        prop_oneof![
            "[a-z]{1,12}@[a-z]{1,10}\\.(com|org)",
            "[a-z ]{0,12}",
            "[a-z]{1,8}@",
        ]
    }

    proptest! {
        /// The estimate never falls below the plain base64 length, and never shrinks as the
        /// file grows (a larger file is never allowed where a smaller one was refused).
        #[test]
        fn the_mail_size_is_monotone_and_covers_the_encoding(a in 0_u64..200_000_000, step in 0_u64..1_000_000) {
            let b = a + step;
            prop_assert!(mail_size(a) <= mail_size(b));
            prop_assert!(mail_size(a) >= a.div_ceil(3) * 4);
        }

        /// Any small ZIP-like file passes; the same bytes without the ZIP start never do.
        #[test]
        fn format_is_decided_by_the_start_of_the_file(tail in proptest::collection::vec(any::<u8>(), 0..2048), head in proptest::collection::vec(any::<u8>(), 4..8)) {
            let mut zip = b"PK\x03\x04".to_vec();
            zip.extend_from_slice(&tail);
            prop_assert_eq!(check_file(&zip), Ok(()));
            prop_assume!(!head.starts_with(b"PK\x03\x04"));
            let mut other = head;
            other.extend_from_slice(&tail);
            prop_assert_eq!(check_file(&other), Err(Reason::UnsupportedFormat));
        }

        /// An address is used exactly when the index names an entry that parses.
        #[test]
        fn an_address_is_used_only_when_the_index_names_a_valid_one(list in proptest::collection::vec(address(), 0..5), index in -2_i32..7) {
            let expected = usize::try_from(index)
                .ok()
                .and_then(|i| list.get(i))
                .filter(|text| lettre::Address::from_str(text).is_ok());
            match address_at(&list, index) {
                Ok(found) => prop_assert_eq!(Some(found), expected.map(String::as_str)),
                Err(reason) => {
                    prop_assert_eq!(reason, Reason::NoAddress);
                    prop_assert!(expected.is_none());
                }
            }
        }
    }
}

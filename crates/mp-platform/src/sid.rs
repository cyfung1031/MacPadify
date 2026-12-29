//! The user SID that the agent hands to its elevated helper (WINDOWS_INTEGRATION.md §6).
//! Portable, so the parsing is tested everywhere.

use std::fmt;

/// The most sub-authorities a SID can have (`SID_MAX_SUB_AUTHORITIES`).
const MAX_SUB_AUTHORITIES: usize = 15;

/// A Windows user SID in the form `ConvertSidToStringSidW` writes: `S-1-5-21-…`, with decimal
/// numbers and no leading zeros. Every SID then has one spelling, so equal text is an equal SID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSid(String);

impl UserSid {
    /// `text` as a SID, or `None` when it is not one in that form. An identifier authority of 2^32
    /// or more, which Windows writes in hexadecimal, is not accepted: no user account has one.
    pub fn parse(text: &str) -> Option<UserSid> {
        let numbers: Vec<&str> = text.strip_prefix("S-1-")?.split('-').collect();
        // The identifier authority, then the sub-authorities.
        let valid = (2..=1 + MAX_SUB_AUTHORITIES).contains(&numbers.len())
            && numbers.iter().all(|n| is_canonical_u32(n));
        valid.then(|| UserSid(text.to_owned()))
    }

    /// Whether this names a Microsoft account online (`S-1-11-…`). A lookup by name can return it;
    /// the local account that signs in with it has another SID.
    pub fn is_microsoft_account_alias(&self) -> bool {
        self.0.starts_with("S-1-11-")
    }
}

fn is_canonical_u32(text: &str) -> bool {
    // `u32::from_str` also takes a leading `+` and leading zeros; printing it back rules them out.
    text.parse::<u32>().is_ok_and(|n| n.to_string() == text)
}

impl fmt::Display for UserSid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_sids_are_accepted_and_print_unchanged() {
        for text in [
            "S-1-5-18",
            "S-1-5-21-1004336348-1177238915-682003330-1001",
            // A Microsoft Entra account.
            "S-1-12-1-4294967295-0-1-2",
            "S-1-5-1-2-3-4-5-6-7-8-9-10-11-12-13-14-15",
        ] {
            assert_eq!(UserSid::parse(text).unwrap().to_string(), text);
        }
    }

    #[test]
    fn anything_else_is_rejected() {
        for text in [
            "",
            "S-1",
            "S-1-",
            "S-1-5",
            "S-1-5-",
            "S-1-5--21",
            "S-2-5-21-1",
            "s-1-5-21-1",
            " S-1-5-21-1",
            "S-1-5-21-1 ",
            "S-1-5-21-1\n",
            "S-1-5-21-01",
            "S-1-5-21-+1",
            "S-1-5-21-4294967296",
            "S-1-5-21-x",
            "S-1-0x5-21-1",
            "S-1-5-1-2-3-4-5-6-7-8-9-10-11-12-13-14-15-16",
            r"PC\me",
            "S-1-5-21-1\" --uninstall",
        ] {
            assert_eq!(UserSid::parse(text), None, "{text:?}");
        }
    }
}

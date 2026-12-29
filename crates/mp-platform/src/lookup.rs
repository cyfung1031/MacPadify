//! What "Look up" asks for the text found under the pointer. Portable, so it is tested everywhere;
//! `windows/lookup.rs` finds the text and opens the address.

/// Longest text that is looked up, in characters. More is a paragraph, not a word.
const MAX_CHARS: usize = 60;
/// Most words looked up together: a name or a short term.
const MAX_WORDS: usize = 3;

/// The address that defines `text`, or `None` when it is not a word or a short term. Punctuation
/// around the word is dropped.
pub fn address(text: &str) -> Option<String> {
    let word = text.trim_matches(|c: char| !c.is_alphanumeric());
    let words = word.split_whitespace().count();
    if words == 0 || words > MAX_WORDS || word.chars().count() > MAX_CHARS {
        return None;
    }
    if !word.chars().any(char::is_alphabetic) || word.chars().any(char::is_control) {
        return None;
    }
    let mut url = String::from("https://www.bing.com/search?q=define+");
    for (i, w) in word.split_whitespace().enumerate() {
        if i > 0 {
            url.push('+');
        }
        for b in w.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                url.push(b.into());
            } else {
                url.push_str(&format!("%{b:02X}"));
            }
        }
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::address;

    #[test]
    fn a_word_becomes_a_search_for_its_definition() {
        let q = |t| address(t).map(|u| u.rsplit_once("define+").unwrap().1.to_owned());
        assert_eq!(q("serendipity ").as_deref(), Some("serendipity"));
        assert_eq!(q("(\u{201c}don't\u{201d}),").as_deref(), Some("don%27t"));
        assert_eq!(q("New  York").as_deref(), Some("New+York"));
        assert_eq!(q("Übung").as_deref(), Some("%C3%9Cbung"));
        assert_eq!(q("辞書").as_deref(), Some("%E8%BE%9E%E6%9B%B8"));
    }

    #[test]
    fn nothing_that_could_leave_the_query_gets_into_the_address() {
        let u = address("a&b=c#d?e/f%g\"h").unwrap();
        let query = u.rsplit_once("define+").unwrap().1;
        assert!(query
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "%-_.~+".contains(c)));
    }

    #[test]
    fn what_is_no_word_is_not_looked_up() {
        for t in ["", "  ", "12.5", "--", "one two three four", "a\u{0}b"] {
            assert_eq!(address(t), None, "{t:?}");
        }
        assert_eq!(address(&"x".repeat(61)), None);
    }
}

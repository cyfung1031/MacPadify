//! What "Look up" asks for the text found under the pointer, and what it makes of the answer.
//! Portable, so it is tested everywhere; `windows/lookup.rs` finds the text and shows the answer.

/// Longest text that is looked up, in characters. More is a paragraph, not a word.
const MAX_CHARS: usize = 60;
/// Most words looked up together: a name or a short term.
const MAX_WORDS: usize = 3;
/// Most meanings shown, in all and for one part of speech.
const MAX_SENSES: usize = 5;
const MAX_PER_PART: usize = 3;
/// Longest meaning shown, in characters.
const MAX_MEANING: usize = 240;

/// The dictionary.
pub const HOST: &str = "en.wiktionary.org";

/// One meaning of a word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sense {
    /// "Noun", "Verb", and the language of the word when it is not English.
    pub part: String,
    /// What it means.
    pub meaning: String,
}

/// The word or short term in `text`, or `None` when it is neither. Punctuation around it is dropped.
pub fn term(text: &str) -> Option<String> {
    let word = text.trim_matches(|c: char| !c.is_alphanumeric());
    let words = word.split_whitespace().count();
    if words == 0 || words > MAX_WORDS || word.chars().count() > MAX_CHARS {
        return None;
    }
    if !word.chars().any(char::is_alphabetic) || word.chars().any(char::is_control) {
        return None;
    }
    let words: Vec<&str> = word.split_whitespace().collect();
    Some(words.join(" "))
}

/// `term` for use in an address, with `space` between its words.
fn encoded(term: &str, space: char) -> String {
    let mut out = String::new();
    for b in term.bytes() {
        if b == b' ' {
            out.push(space);
        } else if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b.into());
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The web search for the meaning of `term`.
pub fn web_address(term: &str) -> String {
    format!(
        "https://www.bing.com/search?q=define+{}",
        encoded(term, '+')
    )
}

/// The path on [`HOST`] of the meanings of `term`.
pub fn dictionary_path(term: &str) -> String {
    format!("/api/rest_v1/page/definition/{}", encoded(term, '_'))
}

/// What to look up when the dictionary does not have `term`: the word as it is inside a sentence.
pub fn in_lower_case(term: &str) -> Option<String> {
    let lower = term.to_lowercase();
    (lower != term).then_some(lower)
}

/// The first meanings in the dictionary's answer: those of the English word, or else those of the
/// word in `language` (`fr`), or else in any other. Empty when the answer has none.
pub fn senses(json: &str, language: &str) -> Vec<Sense> {
    let Ok(serde_json::Value::Object(all)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    let mut keys: Vec<&str> = vec!["en", language];
    keys.extend(all.keys().map(String::as_str));
    for key in keys {
        let mut out = Vec::new();
        for entry in all
            .get(key)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let text = |name: &str| entry[name].as_str().unwrap_or_default();
            let part = match text("language") {
                "" | "English" => text("partOfSpeech").to_owned(),
                other => format!("{} ({other})", text("partOfSpeech")),
            };
            let meanings = entry["definitions"].as_array().into_iter().flatten();
            let meanings = meanings
                .filter_map(|d| d["definition"].as_str())
                .map(plain)
                .filter(|m| !m.is_empty());
            out.extend(meanings.take(MAX_PER_PART).map(|meaning| Sense {
                part: part.clone(),
                meaning,
            }));
        }
        if !out.is_empty() {
            out.truncate(MAX_SENSES);
            return out;
        }
    }
    Vec::new()
}

/// The text of a piece of HTML, on one line and not too long.
fn plain(html: &str) -> String {
    let mut text = String::new();
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        text.push_str(&rest[..start]);
        rest = &rest[start..];
        // What is between these is no text.
        let hidden = ["style", "script"].iter().find(|tag| {
            rest[1..]
                .get(..tag.len())
                .is_some_and(|t| t.eq_ignore_ascii_case(tag))
        });
        let end = match hidden {
            Some(tag) => rest.find(&format!("</{tag}>")).map(|i| i + tag.len() + 3),
            None => rest.find('>').map(|i| i + 1),
        };
        rest = end.map_or("", |end| &rest[end..]);
    }
    text.push_str(rest);
    for (entity, c) in [
        ("&nbsp;", " "),
        ("&#160;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ] {
        text = text.replace(entity, c);
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let text = words.join(" ");
    if text.chars().count() <= MAX_MEANING {
        return text;
    }
    let cut: String = text.chars().take(MAX_MEANING).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_cleaned_and_becomes_an_address() {
        let q = |t| {
            term(t).map(|t| {
                let path = dictionary_path(&t);
                (
                    web_address(&t).rsplit_once("define+").unwrap().1.to_owned(),
                    path.rsplit_once('/').unwrap().1.to_owned(),
                )
            })
        };
        let both = |a: &str, b: &str| Some((a.to_owned(), b.to_owned()));
        assert_eq!(q("serendipity "), both("serendipity", "serendipity"));
        assert_eq!(q("(\u{201c}don't\u{201d}),"), both("don%27t", "don%27t"));
        assert_eq!(q("New  York"), both("New+York", "New_York"));
        assert_eq!(q("Übung"), both("%C3%9Cbung", "%C3%9Cbung"));
        assert_eq!(q("辞書"), both("%E8%BE%9E%E6%9B%B8", "%E8%BE%9E%E6%9B%B8"));
        assert_eq!(in_lower_case("Running").as_deref(), Some("running"));
        assert_eq!(in_lower_case("running"), None);
    }

    #[test]
    fn nothing_that_could_leave_the_query_gets_into_the_address() {
        let t = term("a&b=c#d?e/f%g\"h").unwrap();
        for part in [encoded(&t, '+'), encoded(&t, '_')] {
            assert!(part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "%-_.~+".contains(c)));
        }
    }

    #[test]
    fn what_is_no_word_is_not_looked_up() {
        for t in ["", "  ", "12.5", "--", "one two three four", "a\u{0}b"] {
            assert_eq!(term(t), None, "{t:?}");
        }
        assert_eq!(term(&"x".repeat(61)), None);
    }

    fn entry(language: &str, part: &str, meanings: &[&str]) -> serde_json::Value {
        let all = meanings
            .iter()
            .map(|m| serde_json::json!({ "definition": m }));
        serde_json::json!({
            "partOfSpeech": part, "language": language, "definitions": all.collect::<Vec<_>>(),
        })
    }

    #[test]
    fn the_english_meanings_come_first_as_plain_text() {
        let json = serde_json::json!({
            "de": [entry("German", "Noun", &["never"])],
            "en": [
                entry("English", "Noun", &[
                    "A <a href=\"/wiki/x\" title=\"a>b\">fortunate</a> &amp;\n  <b>lucky</b> find.",
                    "<style data-x>.a{}</style>",
                    "Two", "Three", "Four",
                ]),
                entry("English", "Verb", &["To find", "To seek", "To look"]),
            ],
        });
        let got = senses(&json.to_string(), "fr");
        let of = |part| got.iter().filter(|s| s.part == part).count();
        assert_eq!((of("Noun"), of("Verb")), (3, 2));
        assert!(
            got[0].meaning.ends_with("fortunate & lucky find."),
            "{got:?}"
        );
        assert_eq!(got[1].meaning, "Two");
    }

    #[test]
    fn a_word_of_another_language_is_marked() {
        let json = serde_json::json!({
            "de": [entry("German", "Noun", &["house"])],
            "fr": [entry("French", "Noun", &["home"])],
        });
        let part = |language| senses(&json.to_string(), language)[0].part.clone();
        assert_eq!(part("fr"), "Noun (French)");
        assert_eq!(part("ja"), "Noun (German)");
    }

    #[test]
    fn a_strange_answer_has_no_meanings() {
        for json in [
            "",
            "[]",
            "{}",
            "{\"en\":3}",
            "{\"en\":[{\"definitions\":7}]}",
            "<html>",
        ] {
            assert!(senses(json, "en").is_empty(), "{json}");
        }
        for html in ["<", "a<b", "<style", "<style>x", "é<é>é", "<\u{e9}"] {
            let _ = plain(html);
        }
        let long = plain(&"é ".repeat(500));
        assert!(long.chars().count() <= MAX_MEANING + 1 && long.ends_with('…'));
    }
}

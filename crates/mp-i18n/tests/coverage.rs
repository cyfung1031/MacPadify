//! Every text in the sources is translated into every language, and nothing else is in the files.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use mp_i18n::Lang;

fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, ext, out);
        } else if path.extension().is_some_and(|e| e == ext) {
            out.push(path);
        }
    }
}

/// The string literals right after each `call`, such as `@tr(`.
fn literals(text: &str, call: &str, out: &mut BTreeSet<String>) {
    for (at, _) in text.match_indices(call) {
        // `format(` ends in `t(` as well.
        let glued = |c: char| c.is_alphanumeric() || c == '_';
        if text[..at].chars().next_back().is_some_and(glued) {
            continue;
        }
        if let Some(rest) = text[at + call.len()..].trim_start().strip_prefix('"') {
            out.insert(string(rest));
        }
    }
}

fn string(rest: &str) -> String {
    let mut s = String::new();
    let mut chars = rest.chars();
    loop {
        match chars.next().expect("the string ends") {
            '"' => return s,
            '\\' => match chars.next().expect("an escape") {
                'n' => s.push('\n'),
                // The string goes on at the next line's first character.
                '\n' => {
                    let rest = chars.as_str().trim_start();
                    chars = rest.chars();
                }
                'u' => {
                    let (code, rest) = chars.as_str()[1..].split_once('}').expect("\\u{…}");
                    let code = u32::from_str_radix(code, 16).expect("hexadecimal");
                    s.push(char::from_u32(code).expect("a character"));
                    chars = rest.chars();
                }
                c => s.push(c),
            },
            c => s.push(c),
        }
    }
}

/// A source file. Git may check it out with Windows line endings.
fn source(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

fn crates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn used() -> BTreeSet<String> {
    let mut texts = BTreeSet::new();
    let mut markup = Vec::new();
    files(&crates().join("mp-settings/ui"), "slint", &mut markup);
    for path in markup {
        literals(&source(path), "@tr(", &mut texts);
    }
    let mut rust = Vec::new();
    for name in ["mp-settings", "mp-agent", "mp-platform"] {
        files(&crates().join(name).join("src"), "rs", &mut rust);
    }
    for path in rust {
        let text = source(path);
        let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
        literals(code, "t(", &mut texts);
        literals(code, "tf(", &mut texts);
    }
    texts
}

fn placeholders(s: &str) -> usize {
    s.matches('{').count()
}

#[test]
fn every_text_is_translated_with_its_placeholders() {
    let texts = used();
    assert!(texts.len() > 150, "the sources were read: {}", texts.len());
    let mut missing = Vec::new();
    for lang in &Lang::ALL[1..] {
        for id in &texts {
            match lang.translate(id) {
                Some(t) => assert_eq!(placeholders(t), placeholders(id), "{lang:?}: {t}"),
                None => missing.push(format!("{lang:?}: {id}")),
            }
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

#[test]
fn the_languages_have_the_same_messages() {
    let ids = |lang: Lang| -> BTreeSet<String> {
        let path = format!("mp-i18n/lang/{}/LC_MESSAGES/mp-settings.po", lang.tag());
        fs::read_to_string(crates().join(path))
            .unwrap()
            .lines()
            .filter_map(|l| l.strip_prefix("msgid \""))
            .map(string)
            .collect()
    };
    let french = ids(Lang::French);
    for lang in [
        Lang::Japanese,
        Lang::SimplifiedChinese,
        Lang::TraditionalChinese,
    ] {
        let other = ids(lang);
        let odd: Vec<_> = french.symmetric_difference(&other).collect();
        assert!(odd.is_empty(), "{lang:?}: {odd:?}");
    }
}

/// The words of this repository are not those of the people who use the program.
#[test]
fn the_texts_have_no_technical_words() {
    const WORDS: [&str; 7] = [
        "engine",
        "engines",
        "registry",
        "ownership",
        "agent",
        "daemon",
        "hook",
    ];
    for text in used() {
        let lower = text.to_lowercase();
        let mut words = lower.split(|c: char| !c.is_alphanumeric());
        assert!(!words.any(|w| WORDS.contains(&w)), "{text}");
    }
}

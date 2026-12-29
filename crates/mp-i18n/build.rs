//! Turns `lang/<tag>/LC_MESSAGES/mp-settings.po` into sorted tables. The settings window's markup
//! gets the same files from the Slint compiler (`mp-settings/build.rs`), which fixes their place
//! and name.

use std::fmt::Write as _;
use std::path::Path;
use std::{env, fs};

const LANGUAGES: [&str; 4] = ["fr-FR", "ja-JP", "zh-CN", "zh-TW"];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let mut out = String::new();
    for tag in LANGUAGES {
        let path = format!("lang/{tag}/LC_MESSAGES/mp-settings.po");
        println!("cargo:rerun-if-changed={path}");
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut entries = parse(&text).unwrap_or_else(|e| panic!("{path}: {e}"));
        entries.sort();
        if let Some(twice) = entries.windows(2).find(|w| w[0].0 == w[1].0) {
            panic!("{path}: {:?} is there twice", twice[0].0);
        }
        let name = tag.replace('-', "_").to_uppercase();
        writeln!(out, "static {name}: &[(&str, &str)] = &[").unwrap();
        for (id, translated) in entries {
            writeln!(out, "    ({id:?}, {translated:?}),").unwrap();
        }
        writeln!(out, "];").unwrap();
    }
    let dir = env::var_os("OUT_DIR").expect("OUT_DIR");
    fs::write(Path::new(&dir).join("tables.rs"), out).expect("write tables.rs");
}

/// The translated messages. Understands what these files use: comments, `msgid`, `msgstr` and
/// strings that go on over several lines.
fn parse(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut in_id = false;
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let quoted = if let Some(rest) = line.strip_prefix("msgid ") {
            entries.push(Default::default());
            in_id = true;
            rest
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            in_id = false;
            rest
        } else {
            line
        };
        let part = unquote(quoted).ok_or_else(|| format!("line {}: {line}", n + 1))?;
        let last = entries.last_mut().ok_or("text before the first msgid")?;
        if in_id { &mut last.0 } else { &mut last.1 }.push_str(&part);
    }
    // The header has an empty id.
    entries.retain(|(id, translated)| !id.is_empty() && !translated.is_empty());
    Ok(entries)
}

fn unquote(s: &str) -> Option<String> {
    let inner = s.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next()? {
                'n' => '\n',
                c @ ('"' | '\\') => c,
                _ => return None,
            },
            '"' => return None,
            c => c,
        });
    }
    Some(out)
}

//! The languages of MacPadify (docs/UI_DESIGN.md §8).
//!
//! The English text is the key: a message without a translation shows in English. The `.po` files in
//! `lang/` hold the translations for the settings window's markup and for Rust alike.
//!
//! Details of a failure (what Windows answered, file errors) and the log stay English, so that they
//! can be searched for and understood in a bug report.

use std::sync::atomic::{AtomicU8, Ordering};

include!(concat!(env!("OUT_DIR"), "/tables.rs"));

/// A language MacPadify speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    /// The language of the source text.
    English,
    /// French.
    French,
    /// Japanese.
    Japanese,
    /// Chinese in simplified characters.
    SimplifiedChinese,
    /// Chinese in traditional characters.
    TraditionalChinese,
}

impl Lang {
    /// Every language, in the order the settings window lists them.
    pub const ALL: [Lang; 5] = [
        Lang::English,
        Lang::French,
        Lang::Japanese,
        Lang::SimplifiedChinese,
        Lang::TraditionalChinese,
    ];

    /// The language tag; also the name of the folder in `lang/`.
    pub fn tag(self) -> &'static str {
        match self {
            Lang::English => "en-US",
            Lang::French => "fr-FR",
            Lang::Japanese => "ja-JP",
            Lang::SimplifiedChinese => "zh-CN",
            Lang::TraditionalChinese => "zh-TW",
        }
    }

    /// The language's own name for itself.
    pub fn name(self) -> &'static str {
        match self {
            Lang::English => "English",
            Lang::French => "Français",
            Lang::Japanese => "日本語",
            Lang::SimplifiedChinese => "简体中文",
            Lang::TraditionalChinese => "繁體中文",
        }
    }

    /// The language for a tag such as `fr-CA`, `zh-Hant-HK` or `ja_JP.UTF-8`. `None` for one
    /// MacPadify does not speak.
    pub fn from_tag(tag: &str) -> Option<Lang> {
        let tag = tag.split(['.', '@']).next()?.to_ascii_lowercase();
        let mut parts = tag.split(['-', '_']);
        match parts.next()? {
            "en" => Some(Lang::English),
            "fr" => Some(Lang::French),
            "ja" => Some(Lang::Japanese),
            "zh" => {
                let rest: Vec<&str> = parts.collect();
                // The script decides; without one, the region.
                let traditional = rest.contains(&"hant")
                    || (!rest.contains(&"hans")
                        && rest.iter().any(|p| ["tw", "hk", "mo"].contains(p)));
                Some(if traditional {
                    Lang::TraditionalChinese
                } else {
                    Lang::SimplifiedChinese
                })
            }
            _ => None,
        }
    }

    /// The language for `general.language`: a tag, or `"system"` for the one Windows uses
    /// (`system`, a tag too). English when MacPadify does not speak it.
    pub fn resolve(setting: &str, system: &str) -> Lang {
        let tag = if setting == "system" { system } else { setting };
        Lang::from_tag(tag).unwrap_or(Lang::English)
    }

    fn table(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Lang::English => &[],
            Lang::French => FR_FR,
            Lang::Japanese => JA_JP,
            Lang::SimplifiedChinese => ZH_CN,
            Lang::TraditionalChinese => ZH_TW,
        }
    }

    /// Every translated text. None for English, which is the source.
    pub fn messages(self) -> impl Iterator<Item = &'static str> {
        self.table().iter().map(|(_, text)| *text)
    }

    /// The translation of the English text `id`. `None` for English, and for text without one.
    pub fn translate(self, id: &str) -> Option<&'static str> {
        let table = self.table();
        let i = table.binary_search_by(|(k, _)| (*k).cmp(id)).ok()?;
        Some(table[i].1)
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Sets the language of this process.
pub fn set_language(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

/// The language of this process. English until [`set_language`].
pub fn language() -> Lang {
    Lang::ALL[usize::from(CURRENT.load(Ordering::Relaxed))]
}

/// `id` in the language of this process.
pub fn t(id: &'static str) -> &'static str {
    language().translate(id).unwrap_or(id)
}

/// `id` in the language of this process, with its placeholders filled in: `{}` takes the next of
/// `args`, `{0}` the first one, and so on. A translation may need another order.
pub fn tf(id: &'static str, args: &[&str]) -> String {
    fill(t(id), args)
}

/// See [`tf`]. A placeholder without an argument stays as it is.
pub fn fill(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    let mut next = 0;
    while let Some(start) = rest.find('{') {
        let (before, from) = rest.split_at(start);
        out.push_str(before);
        let Some(end) = from.find('}') else {
            rest = from;
            break;
        };
        let inner = &from[1..end];
        let index = if inner.is_empty() {
            next += 1;
            Some(next - 1)
        } else {
            inner.parse::<usize>().ok()
        };
        match index.and_then(|i| args.get(i)) {
            Some(arg) => out.push_str(arg),
            None => out.push_str(&from[..=end]),
        }
        rest = &from[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_find_their_language() {
        for (tag, want) in [
            ("en-GB", Some(Lang::English)),
            ("fr", Some(Lang::French)),
            ("fr_CA.UTF-8", Some(Lang::French)),
            ("ja-JP", Some(Lang::Japanese)),
            ("zh", Some(Lang::SimplifiedChinese)),
            ("zh-SG", Some(Lang::SimplifiedChinese)),
            ("zh-Hans-HK", Some(Lang::SimplifiedChinese)),
            ("zh-HK", Some(Lang::TraditionalChinese)),
            ("zh-Hant", Some(Lang::TraditionalChinese)),
            ("de-DE", None),
            ("C", None),
            ("", None),
        ] {
            assert_eq!(Lang::from_tag(tag), want, "{tag}");
        }
        for lang in Lang::ALL {
            assert_eq!(Lang::from_tag(lang.tag()), Some(lang));
        }
    }

    #[test]
    fn the_setting_wins_over_windows() {
        assert_eq!(Lang::resolve("system", "ja-JP"), Lang::Japanese);
        assert_eq!(Lang::resolve("fr-FR", "ja-JP"), Lang::French);
        assert_eq!(Lang::resolve("system", "de-DE"), Lang::English);
        assert_eq!(Lang::resolve("de-DE", "ja-JP"), Lang::English);
    }

    #[test]
    fn languages_keep_their_place() {
        for (i, lang) in Lang::ALL.iter().enumerate() {
            assert_eq!(*lang as usize, i);
        }
    }

    #[test]
    fn placeholders_are_filled_in_any_order() {
        assert_eq!(fill("a {} b {}", &["1", "2"]), "a 1 b 2");
        assert_eq!(fill("{1}、{0}", &["1", "2"]), "2、1");
        assert_eq!(fill("{} {", &["{}"]), "{} {");
        assert_eq!(fill("{} {x}", &[]), "{} {x}");
    }

    #[test]
    fn unknown_text_has_no_translation() {
        assert_eq!(Lang::French.translate("Tap to clack"), None);
        assert!(Lang::French.translate("Tap to click").is_some());
        assert_eq!(Lang::English.translate("Tap to click"), None);
    }
}

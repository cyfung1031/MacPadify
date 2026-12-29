//! Fonts for the scripts that the font of the window does not have (docs/UI_DESIGN.md §8).
//!
//! Left alone, the toolkit asks Windows for one font per script. On an English Windows that is a
//! Japanese one for all Han characters, and those it lacks, many Chinese ones, are left blank.

use mp_i18n::Lang;
use slint::fontique_012::fontique::{Collection, FallbackKey, FamilyId, Script};

/// Fonts that come with Windows 10 and 11 in every language, the best for `lang` first. All of them,
/// because the list of languages shows every language in its own characters.
fn families(lang: Lang) -> [&'static str; 3] {
    const SIMPLIFIED: &str = "Microsoft YaHei UI";
    const TRADITIONAL: &str = "Microsoft JhengHei UI";
    const JAPANESE: &str = "Yu Gothic UI";
    match lang {
        Lang::Japanese => [JAPANESE, SIMPLIFIED, TRADITIONAL],
        Lang::TraditionalChinese => [TRADITIONAL, SIMPLIFIED, JAPANESE],
        Lang::English | Lang::French | Lang::SimplifiedChinese => {
            [SIMPLIFIED, TRADITIONAL, JAPANESE]
        }
    }
}

/// Makes the window look for Chinese and Japanese characters in the fonts for `lang`. Where there are
/// none of these fonts, as on Linux, the choice stays with the system.
pub fn use_fonts_for(lang: Lang) {
    set_fallbacks(&mut slint::fontique_012::shared_collection(), lang);
}

fn set_fallbacks(collection: &mut Collection, lang: Lang) -> Vec<FamilyId> {
    let ids: Vec<FamilyId> = families(lang)
        .iter()
        .filter_map(|name| collection.family_id(name))
        .collect();
    if !ids.is_empty() {
        for script in [b"Hani", b"Hira", b"Kana"] {
            let key = FallbackKey::new(Script::from_bytes(*script), None);
            collection.set_fallbacks(key, ids.iter().copied());
        }
    }
    ids
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use slint::fontique_012::fontique::{CollectionOptions, SourceCache};
    use std::collections::BTreeSet;

    /// No character of the window is left blank, in any language, also on an English Windows.
    #[test]
    fn windows_has_a_glyph_for_every_character() {
        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: true,
        });
        let mut cache = SourceCache::default();
        for lang in Lang::ALL {
            let mut ids = set_fallbacks(&mut collection, lang);
            assert_eq!(ids.len(), 3, "{:?} on this Windows", families(lang));
            ids.push(collection.family_id("Segoe UI").expect("Segoe UI"));
            let mut missing: BTreeSet<char> = lang
                .messages()
                .chain(Lang::ALL.map(Lang::name))
                .flat_map(str::chars)
                .filter(|c| !c.is_whitespace())
                .collect();
            assert!(missing.len() > 10);
            for id in ids {
                let family = collection.family(id).expect("family");
                let font = family.default_font().expect("font");
                let data = font.load(Some(&mut cache)).expect("font file");
                let map = font
                    .charmap_index()
                    .charmap(data.as_ref())
                    .expect("charmap");
                missing.retain(|c| map.map(*c).is_none_or(|glyph| glyph == 0));
            }
            assert!(missing.is_empty(), "{lang:?}: {missing:?}");
        }
    }
}

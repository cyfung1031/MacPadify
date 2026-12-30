//! `"Ctrl+Win+Left"` ↔ key strokes (modifiers down, key down/up, modifiers up in reverse).
//!
//! Grammar (SETTINGS_SPEC.md §1, §6): keys are separated by `+`; names are case-insensitive;
//! whitespace around a name is ignored; a repeated key is pressed once. The `+` key itself is
//! spelled `Plus` (and `-` as `Minus`), because `+` is the separator.
//!
//! Semantics: names are Windows virtual keys, i.e. physical key positions, not characters.
//! `Plus` is `VK_OEM_PLUS` (the `=`/`+` key on US layouts); a literal `+` character needs
//! `Shift+Plus` there. Modifiers (Ctrl, Shift, Alt, Win) are always pressed first, whatever
//! order they are written in, so `A+Ctrl` sends the same strokes as `Ctrl+A`. At most
//! [`MAX_CHORD_KEYS`] distinct keys.

use mp_core::{KeyStroke, VirtualKey};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
/// Why a chord does not parse.
pub enum ChordError {
    #[error("empty shortcut")]
    /// Nothing but separators and spaces.
    Empty,
    #[error("empty key name in shortcut (spell the + key as `Plus`)")]
    /// An empty name between separators, as in `"Ctrl++"`.
    EmptyKey,
    #[error("unknown key `{0}`")]
    /// A name that is not a known key.
    UnknownKey(String),
    #[error("too many keys in shortcut (at most {MAX_CHORD_KEYS})")]
    /// More than [`MAX_CHORD_KEYS`] distinct keys.
    TooManyKeys,
}

/// Most distinct keys one chord may press.
pub const MAX_CHORD_KEYS: usize = 8;

/// Ctrl, Shift, Alt, Win.
fn is_modifier(vk: VirtualKey) -> bool {
    matches!(vk.0, 0x10 | 0x11 | 0x12 | 0x5B)
}

/// A global hotkey: modifiers and one other key, as `RegisterHotKey` takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    /// `MOD_ALT` 1, `MOD_CONTROL` 2, `MOD_SHIFT` 4, `MOD_WIN` 8.
    pub modifiers: u32,
    /// The virtual key.
    pub key: u32,
}

/// The hotkey `strokes` press, or `None` unless exactly one pressed key is not a modifier.
/// Left and right variants of a modifier count as that modifier.
pub fn hotkey(strokes: &[KeyStroke]) -> Option<Hotkey> {
    let mut modifiers = 0;
    let mut key = None;
    for s in strokes.iter().filter(|s| s.down) {
        match s.vk.0 {
            0x12 | 0xA4 | 0xA5 => modifiers |= 1,
            0x11 | 0xA2 | 0xA3 => modifiers |= 2,
            0x10 | 0xA0 | 0xA1 => modifiers |= 4,
            0x5B | 0x5C => modifiers |= 8,
            vk if key.is_none() => key = Some(u32::from(vk)),
            _ => return None,
        }
    }
    key.map(|key| Hotkey { modifiers, key })
}

/// Windows VK codes for the names the shortcut recorder produces. Case-insensitive, trims whitespace.
pub fn vk_from_name(name: &str) -> Option<VirtualKey> {
    let n = name.trim().to_ascii_lowercase();
    let vk: u16 = match n.as_str() {
        "ctrl" | "control" => 0x11,
        "shift" => 0x10,
        "alt" => 0x12,
        "win" | "meta" | "super" => 0x5B,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "esc" | "escape" => 0x1B,
        "space" => 0x20,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "plus" | "=" => 0xBB,
        "minus" | "-" => 0xBD,
        "comma" | "," => 0xBC,
        "period" | "." => 0xBE,
        // The keys that carry these characters on a US keyboard; elsewhere the keys in their place.
        ";" => 0xBA,
        "/" => 0xBF,
        "`" => 0xC0,
        "[" => 0xDB,
        "\\" => 0xDC,
        "]" => 0xDD,
        "'" => 0xDE,
        "printscreen" => 0x2C,
        "menu" => 0x5D,
        "browserback" => 0xA6,
        "browserforward" => 0xA7,
        "volumemute" => 0xAD,
        "volumedown" => 0xAE,
        "volumeup" => 0xAF,
        "medianext" => 0xB0,
        "mediaprev" => 0xB1,
        "mediaplaypause" => 0xB3,
        _ => {
            let bytes = n.as_bytes();
            match bytes {
                [c] if c.is_ascii_alphanumeric() => c.to_ascii_uppercase() as u16,
                [b'f', rest @ ..] if !rest.is_empty() => {
                    let k: u16 = std::str::from_utf8(rest).ok()?.parse().ok()?;
                    if (1..=24).contains(&k) {
                        0x70 + k - 1
                    } else {
                        return None;
                    }
                }
                _ => return None,
            }
        }
    };
    Some(VirtualKey(vk))
}

/// Canonical name for a VK that `vk_from_name` can produce; the inverse of `vk_from_name`
/// for every VK it returns. `None` for codes outside the recorder's set.
fn canonical_name(vk: u16) -> Option<String> {
    let name = match vk {
        0x30..=0x39 | 0x41..=0x5A => return Some(char::from(vk as u8).to_string()),
        0x70..=0x87 => return Some(format!("F{}", vk - 0x70 + 1)),
        0x11 => "Ctrl",
        0x10 => "Shift",
        0x12 => "Alt",
        0x5B => "Win",
        0x09 => "Tab",
        0x0D => "Enter",
        0x1B => "Esc",
        0x20 => "Space",
        0x08 => "Backspace",
        0x2E => "Delete",
        0x2D => "Insert",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0xBB => "Plus",
        0xBD => "Minus",
        0xBC => "Comma",
        0xBE => "Period",
        0xBA => ";",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        0x2C => "PrintScreen",
        0x5D => "Menu",
        0xA6 => "BrowserBack",
        0xA7 => "BrowserForward",
        0xAD => "VolumeMute",
        0xAE => "VolumeDown",
        0xAF => "VolumeUp",
        0xB0 => "MediaNext",
        0xB1 => "MediaPrev",
        0xB3 => "MediaPlayPause",
        _ => return None,
    };
    Some(name.to_string())
}

/// Human-readable chord (`"Ctrl+Win+Left"`) for a list of virtual keys, joined with `+`.
/// Returns `None` for an empty list or a key without a canonical name. `parse_chord` of the
/// result yields the same keys (repeated input keys collapse to one), modifiers first.
pub fn format_chord(keys: &[VirtualKey]) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    let names: Option<Vec<String>> = keys.iter().map(|k| canonical_name(k.0)).collect();
    Some(names?.join("+"))
}

/// Parses a chord into key strokes: every distinct key down (modifiers first, each group in
/// written order), then up in reverse.
/// Errors: all-blank input → `Empty`; an empty segment (`"Ctrl+"`, `"Ctrl++"`) → `EmptyKey`;
/// an unrecognised name → `UnknownKey`; more than [`MAX_CHORD_KEYS`] distinct keys →
/// `TooManyKeys`. Scratch space is bounded by `MAX_CHORD_KEYS`, whatever the input length.
pub fn parse_chord(chord: &str) -> Result<Vec<KeyStroke>, ChordError> {
    if chord.split('+').all(|p| p.trim().is_empty()) {
        return Err(ChordError::Empty);
    }
    let mut keys: Vec<VirtualKey> = Vec::with_capacity(MAX_CHORD_KEYS);
    for part in chord.split('+').map(str::trim) {
        if part.is_empty() {
            return Err(ChordError::EmptyKey);
        }
        let vk = vk_from_name(part).ok_or_else(|| ChordError::UnknownKey(part.to_string()))?;
        if !keys.contains(&vk) {
            if keys.len() == MAX_CHORD_KEYS {
                return Err(ChordError::TooManyKeys);
            }
            keys.push(vk);
        }
    }
    // Stable: modifiers keep their written order, and so do the other keys.
    keys.sort_by_key(|&vk| !is_modifier(vk));
    let mut out: Vec<KeyStroke> = keys
        .iter()
        .map(|&vk| KeyStroke { vk, down: true })
        .collect();
    out.extend(keys.iter().rev().map(|&vk| KeyStroke { vk, down: false }));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every name `vk_from_name` accepts, with its VK.
    const NAMES: &[(&str, u16)] = &[
        ("ctrl", 0x11),
        ("control", 0x11),
        ("shift", 0x10),
        ("alt", 0x12),
        ("win", 0x5B),
        ("meta", 0x5B),
        ("super", 0x5B),
        ("tab", 0x09),
        ("enter", 0x0D),
        ("return", 0x0D),
        ("esc", 0x1B),
        ("escape", 0x1B),
        ("space", 0x20),
        ("backspace", 0x08),
        ("delete", 0x2E),
        ("del", 0x2E),
        ("insert", 0x2D),
        ("home", 0x24),
        ("end", 0x23),
        ("pageup", 0x21),
        ("pagedown", 0x22),
        ("left", 0x25),
        ("up", 0x26),
        ("right", 0x27),
        ("down", 0x28),
        ("plus", 0xBB),
        ("=", 0xBB),
        ("minus", 0xBD),
        ("-", 0xBD),
        ("browserback", 0xA6),
        ("browserforward", 0xA7),
        ("volumemute", 0xAD),
        ("volumedown", 0xAE),
        ("volumeup", 0xAF),
        ("medianext", 0xB0),
        ("mediaprev", 0xB1),
        ("mediaplaypause", 0xB3),
    ];

    /// Small deterministic PRNG (LCG) so property loops need no dependency.
    struct Lcg(u64);
    impl Lcg {
        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.next_u64() as usize % items.len()]
        }
    }

    fn vks(strokes: &[KeyStroke]) -> Vec<(u16, bool)> {
        strokes.iter().map(|k| (k.vk.0, k.down)).collect()
    }

    #[test]
    fn chord_presses_then_releases_in_reverse() {
        let s = parse_chord("Ctrl+Win+Left").unwrap();
        assert_eq!(
            vks(&s),
            vec![
                (0x11, true),
                (0x5B, true),
                (0x25, true),
                (0x25, false),
                (0x5B, false),
                (0x11, false)
            ]
        );
    }

    #[test]
    fn single_key_chord_is_one_press_and_release() {
        assert_eq!(
            vks(&parse_chord("Win").unwrap()),
            vec![(0x5B, true), (0x5B, false)]
        );
    }

    #[test]
    fn letters_digits_and_function_keys() {
        assert_eq!(vk_from_name("d"), Some(VirtualKey(b'D' as u16)));
        assert_eq!(vk_from_name("7"), Some(VirtualKey(b'7' as u16)));
        assert_eq!(vk_from_name("F12"), Some(VirtualKey(0x7B)));
        assert_eq!(vk_from_name("F25"), None);
    }

    #[test]
    fn function_key_range_is_f1_to_f24_exactly() {
        assert_eq!(vk_from_name("f1"), Some(VirtualKey(0x70)));
        assert_eq!(vk_from_name("f24"), Some(VirtualKey(0x87)));
        assert_eq!(vk_from_name("f0"), None);
        assert_eq!(
            vk_from_name("f"),
            Some(VirtualKey(b'F' as u16)),
            "bare f is the letter key"
        );
        assert_eq!(
            vk_from_name("f99999999999999999999"),
            None,
            "overflowing number is rejected"
        );
        assert_eq!(vk_from_name("f1x"), None);
    }

    #[test]
    fn every_name_maps_to_its_vk_in_every_case_and_with_padding() {
        for &(name, vk) in NAMES {
            let upper = name.to_ascii_uppercase();
            let mixed: String = name
                .char_indices()
                .map(|(i, c)| {
                    if i % 2 == 0 {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect();
            for variant in [name.to_string(), upper, mixed, format!("  {name}\t")] {
                assert_eq!(
                    vk_from_name(&variant),
                    Some(VirtualKey(vk)),
                    "variant {variant:?}"
                );
            }
        }
    }

    #[test]
    fn chord_parsing_is_case_and_whitespace_insensitive() {
        let canonical = parse_chord("Ctrl+Win+Left").unwrap();
        for chord in [
            "ctrl+win+left",
            "CTRL+WIN+LEFT",
            "  Ctrl +Win+ Left  ",
            "\tCtrl\t+\tWin+Left ",
        ] {
            assert_eq!(parse_chord(chord), Ok(canonical.clone()), "chord {chord:?}");
        }
    }

    #[test]
    fn every_system_action_chord_parses() {
        for &a in crate::action::SystemAction::ALL {
            if let Some(chord) = a.chord() {
                parse_chord(chord).unwrap_or_else(|e| panic!("{a:?}: {e}"));
            }
        }
    }

    #[test]
    fn errors() {
        assert_eq!(parse_chord(" + "), Err(ChordError::Empty));
        assert_eq!(parse_chord(""), Err(ChordError::Empty));
        assert_eq!(parse_chord("   "), Err(ChordError::Empty));
        assert_eq!(
            parse_chord("Ctrl+Nope"),
            Err(ChordError::UnknownKey("Nope".into()))
        );
    }

    #[test]
    fn empty_segment_is_an_error_not_silently_dropped() {
        // Silently ignoring these would turn "Ctrl++" into a bare Ctrl press.
        assert_eq!(parse_chord("Ctrl+"), Err(ChordError::EmptyKey));
        assert_eq!(parse_chord("+Ctrl"), Err(ChordError::EmptyKey));
        assert_eq!(parse_chord("Ctrl++"), Err(ChordError::EmptyKey));
        assert_eq!(parse_chord("Ctrl+ +T"), Err(ChordError::EmptyKey));
    }

    #[test]
    fn plus_and_minus_keys_are_spelled_by_name() {
        assert_eq!(vks(&parse_chord("Ctrl+Plus").unwrap())[1], (0xBB, true));
        assert_eq!(vks(&parse_chord("Ctrl+Minus").unwrap())[1], (0xBD, true));
        assert_eq!(vks(&parse_chord("Ctrl+=").unwrap())[1], (0xBB, true));
        assert!(matches!(
            parse_chord("+"),
            Err(ChordError::Empty | ChordError::EmptyKey)
        ));
    }

    #[test]
    fn unknown_key_error_reports_the_trimmed_name() {
        assert_eq!(
            parse_chord("Ctrl+ Nope "),
            Err(ChordError::UnknownKey("Nope".into()))
        );
        assert_eq!(
            parse_chord("Sh ift"),
            Err(ChordError::UnknownKey("Sh ift".into()))
        );
    }

    #[test]
    fn repeated_keys_are_pressed_once() {
        assert_eq!(
            vks(&parse_chord("Ctrl+Ctrl+T").unwrap()),
            vec![(0x11, true), (0x54, true), (0x54, false), (0x11, false)]
        );
        assert_eq!(parse_chord("win+WIN").unwrap().len(), 2);
    }

    #[test]
    fn format_chord_uses_canonical_names() {
        let keys = [VirtualKey(0x11), VirtualKey(0x5B), VirtualKey(0x25)];
        assert_eq!(format_chord(&keys).as_deref(), Some("Ctrl+Win+Left"));
        assert_eq!(
            format_chord(&[VirtualKey(0x46), VirtualKey(0x7B)]).as_deref(),
            Some("F+F12")
        );
        assert_eq!(format_chord(&[VirtualKey(0xBB)]).as_deref(), Some("Plus"));
    }

    #[test]
    fn format_chord_rejects_empty_and_unnamed_keys() {
        assert_eq!(format_chord(&[]), None);
        assert_eq!(format_chord(&[VirtualKey(0x11), VirtualKey(0x01)]), None);
        assert_eq!(format_chord(&[VirtualKey(0x88)]), None, "F25 has no name");
    }

    #[test]
    fn canonical_name_is_the_inverse_of_vk_from_name_for_every_vk() {
        // Exhaustive over all 16-bit codes: a name exists iff it round-trips.
        for code in 0..=u16::MAX {
            if let Some(name) = canonical_name(code) {
                assert_eq!(
                    vk_from_name(&name),
                    Some(VirtualKey(code)),
                    "vk {code:#x} name {name}"
                );
            }
        }
    }

    #[test]
    fn format_then_parse_round_trips_every_named_key() {
        for code in 0..=u16::MAX {
            if canonical_name(code).is_some() {
                let chord = format_chord(&[VirtualKey(code)]).unwrap();
                let strokes = parse_chord(&chord).unwrap();
                assert_eq!(
                    vks(&strokes),
                    vec![(code, true), (code, false)],
                    "chord {chord}"
                );
            }
        }
    }

    #[test]
    fn parse_then_format_round_trips_random_chords() {
        let mut rng = Lcg(0x5EED);
        let pool: Vec<&str> = NAMES
            .iter()
            .map(|(n, _)| *n)
            .filter(|n| *n != "=" && *n != "-")
            .collect();
        for _ in 0..2000 {
            let count = 1 + rng.next_u64() as usize % 4;
            let chord: Vec<String> = (0..count)
                .map(|_| {
                    let pad = [" ", "", "\t"][rng.next_u64() as usize % 3];
                    format!("{pad}{}{pad}", rng.pick(&pool))
                })
                .collect();
            let chord = chord.join("+");
            let strokes = parse_chord(&chord).unwrap_or_else(|e| panic!("{chord:?}: {e}"));
            let downs: Vec<VirtualKey> = strokes.iter().filter(|k| k.down).map(|k| k.vk).collect();
            let text = format_chord(&downs).expect("parsed keys always have names");
            assert_eq!(
                parse_chord(&text),
                Ok(strokes),
                "round trip of {chord:?} via {text:?}"
            );
        }
    }

    #[test]
    fn random_chords_always_release_in_reverse_order() {
        let mut rng = Lcg(42);
        let pool: Vec<&str> = NAMES.iter().map(|(n, _)| *n).collect();
        for _ in 0..2000 {
            let count = 1 + rng.next_u64() as usize % 5;
            let chord: Vec<&str> = (0..count).map(|_| *rng.pick(&pool)).collect();
            let strokes = parse_chord(&chord.join("+")).unwrap();
            let n = strokes.len() / 2;
            assert_eq!(strokes.len() % 2, 0);
            for i in 0..n {
                assert!(strokes[i].down, "press phase");
                assert!(!strokes[strokes.len() - 1 - i].down, "release phase");
                assert_eq!(
                    strokes[i].vk,
                    strokes[strokes.len() - 1 - i].vk,
                    "reverse order"
                );
            }
        }
    }

    #[test]
    fn arbitrary_input_never_panics_and_errors_are_consistent() {
        // Fuzz-style: random strings over an alphabet of separators, letters, digits and junk.
        let alphabet: Vec<char> = "+ \tctrlFf0123456789aZ=-é\u{0}€".chars().collect();
        let mut rng = Lcg(7);
        for _ in 0..5000 {
            let len = rng.next_u64() as usize % 12;
            let s: String = (0..len).map(|_| *rng.pick(&alphabet)).collect();
            match parse_chord(&s) {
                Ok(strokes) => {
                    assert!(!strokes.is_empty());
                    assert_eq!(strokes.len() % 2, 0);
                    let downs: Vec<VirtualKey> =
                        strokes.iter().filter(|k| k.down).map(|k| k.vk).collect();
                    let text = format_chord(&downs).expect("parsed keys have names");
                    assert_eq!(parse_chord(&text), Ok(strokes), "input {s:?}");
                }
                Err(ChordError::UnknownKey(k)) => {
                    assert!(!k.trim().is_empty() && vk_from_name(&k).is_none())
                }
                Err(ChordError::Empty) => assert!(s.chars().all(|c| c == '+' || c.is_whitespace())),
                Err(ChordError::EmptyKey) => assert!(s.contains('+')),
                Err(ChordError::TooManyKeys) => assert!(s.matches('+').count() >= MAX_CHORD_KEYS),
            }
        }
    }

    #[test]
    fn modifiers_are_pressed_first_whatever_the_written_order() {
        // Review ACT-03.
        assert_eq!(parse_chord("A+Ctrl"), parse_chord("Ctrl+A"));
        assert_eq!(parse_chord("Left+Win+Ctrl"), parse_chord("Win+Ctrl+Left"));
        let s = parse_chord("Tab+Shift+Alt").unwrap();
        let downs: Vec<u16> = s.iter().filter(|k| k.down).map(|k| k.vk.0).collect();
        assert_eq!(downs, vec![0x10, 0x12, 0x09]);
        assert_eq!(
            parse_chord("control+CTRL+a"),
            parse_chord("Ctrl+A"),
            "aliases collapse"
        );
    }

    #[test]
    fn chord_key_count_is_bounded() {
        assert!(parse_chord("A+B+C+D+E+F+G+H").is_ok());
        assert_eq!(
            parse_chord("A+B+C+D+E+F+G+H+I"),
            Err(ChordError::TooManyKeys)
        );
        // Repeats do not count.
        assert!(parse_chord("A+".repeat(1000).trim_end_matches('+')).is_ok());
    }
}

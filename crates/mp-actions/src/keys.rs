//! `"Ctrl+Win+Left"` → key strokes (modifiers down, key down/up, modifiers up in reverse).

use mp_core::{KeyStroke, VirtualKey};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChordError {
    #[error("empty shortcut")]
    Empty,
    #[error("unknown key `{0}`")]
    UnknownKey(String),
}

/// Windows VK codes for the names the shortcut recorder produces.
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

pub fn parse_chord(chord: &str) -> Result<Vec<KeyStroke>, ChordError> {
    let keys = chord
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|k| vk_from_name(k).ok_or_else(|| ChordError::UnknownKey(k.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    if keys.is_empty() {
        return Err(ChordError::Empty);
    }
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

    #[test]
    fn chord_presses_then_releases_in_reverse() {
        let s = parse_chord("Ctrl+Win+Left").unwrap();
        let codes: Vec<(u16, bool)> = s.iter().map(|k| (k.vk.0, k.down)).collect();
        assert_eq!(
            codes,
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
    fn letters_digits_and_function_keys() {
        assert_eq!(vk_from_name("d"), Some(VirtualKey(b'D' as u16)));
        assert_eq!(vk_from_name("7"), Some(VirtualKey(b'7' as u16)));
        assert_eq!(vk_from_name("F12"), Some(VirtualKey(0x7B)));
        assert_eq!(vk_from_name("F25"), None);
    }

    #[test]
    fn every_system_action_chord_parses() {
        for &a in mp_config::SystemAction::ALL {
            if let Some(chord) = a.chord() {
                parse_chord(chord).unwrap_or_else(|e| panic!("{a:?}: {e}"));
            }
        }
    }

    #[test]
    fn errors() {
        assert_eq!(parse_chord(" + "), Err(ChordError::Empty));
        assert_eq!(
            parse_chord("Ctrl+Nope"),
            Err(ChordError::UnknownKey("Nope".into()))
        );
    }
}

//! The on-disk (TOML) spelling of [`Settings`], kept separate from its serde shape.
//!
//! `Settings` derives serde in one shape, which is also the IPC wire format (JSON, embedded in
//! `Welcome` and `SetSettings`). The settings file needs two spellings JSON does not:
//! - `general.pause_hotkey = "none"`: TOML has no null, so `None` would be omitted and reload as
//!   the default chord. On disk `"none"` or `""` mean `None`; in JSON it stays `null`.
//! - `dragging.button = "primary" | "secondary" | "middle"` (SETTINGS_SPEC.md). On disk the P0
//!   spellings `left` / `right` are still accepted; in JSON the button keeps its `MouseButton`
//!   spelling (`left`, `right`, `middle`).
//!
//! These are applied to the raw TOML table only, so changing the file format never changes the
//! IPC protocol.

use toml::{Table, Value};

use crate::schema::{Settings, CURRENT_VERSION};

/// `general.pause_hotkey` value that means "no hotkey".
const NO_HOTKEY: &str = "none";

/// Converts settings to the table written to disk. The version is always the one this build
/// writes, whatever `s.version` holds: a file must never claim a version it was not written at.
pub fn to_table(s: &Settings) -> Result<Table, toml::ser::Error> {
    let mut table = Table::try_from(s)?;
    table.insert("version".into(), Value::Integer(i64::from(CURRENT_VERSION)));
    if let Some(Value::Table(general)) = table.get_mut("general") {
        if !general.contains_key("pause_hotkey") {
            general.insert("pause_hotkey".into(), Value::String(NO_HOTKEY.into()));
        }
    }
    if let Some(Value::Table(dragging)) = table.get_mut("dragging") {
        if let Some(Value::String(b)) = dragging.get_mut("button") {
            let disk = match b.as_str() {
                "right" => "secondary",
                "middle" => "middle",
                _ => "primary",
            };
            *b = disk.into();
        }
    }
    Ok(table)
}

/// Reads settings from a table in the on-disk spelling. Missing keys take their defaults.
pub fn from_table(mut table: Table) -> Result<Settings, toml::de::Error> {
    let mut no_hotkey = false;
    if let Some(Value::Table(general)) = table.get_mut("general") {
        if let Some(Value::String(h)) = general.get("pause_hotkey") {
            let trimmed = h.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(NO_HOTKEY) {
                no_hotkey = true;
                general.remove("pause_hotkey");
            } else if trimmed.len() != h.len() {
                let trimmed = trimmed.to_owned();
                general.insert("pause_hotkey".into(), Value::String(trimmed));
            }
        }
    }
    if let Some(Value::Table(dragging)) = table.get_mut("dragging") {
        if let Some(Value::String(b)) = dragging.get_mut("button") {
            match b.as_str() {
                "primary" => *b = "left".into(),
                "secondary" => *b = "right".into(),
                _ => {}
            }
        }
    }
    let mut s: Settings = Value::Table(table).try_into()?;
    if no_hotkey {
        s.general.pause_hotkey = None;
    }
    Ok(s)
}

/// Parses settings from TOML text in the on-disk spelling.
pub fn from_str(text: &str) -> Result<Settings, String> {
    let table: Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    from_table(table).map_err(|e| e.to_string())
}

/// Serializes settings to TOML text in the on-disk spelling.
pub fn to_string(s: &Settings) -> Result<String, toml::ser::Error> {
    toml::to_string_pretty(&to_table(s)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{KeyChord, MouseButton};

    #[test]
    fn disk_round_trip_keeps_none_hotkey_and_every_button() {
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            for hotkey in [None, Some(KeyChord::new("Ctrl+Alt+P"))] {
                let mut s = Settings::default();
                s.dragging.button = button;
                s.general.pause_hotkey = hotkey.clone();
                let text = to_string(&s).unwrap();
                assert_eq!(from_str(&text).unwrap(), s, "{text}");
            }
        }
    }

    #[test]
    fn disk_spellings() {
        let mut s = Settings::default();
        s.general.pause_hotkey = None;
        s.dragging.button = MouseButton::Right;
        let text = to_string(&s).unwrap();
        assert!(text.contains("pause_hotkey = \"none\""), "{text}");
        assert!(text.contains("button = \"secondary\""), "{text}");
        for (raw, want) in [
            ("primary", MouseButton::Left),
            ("left", MouseButton::Left),
            ("secondary", MouseButton::Right),
            ("right", MouseButton::Right),
            ("middle", MouseButton::Middle),
        ] {
            let s = from_str(&format!("[dragging]\nbutton = \"{raw}\"\n")).unwrap();
            assert_eq!(s.dragging.button, want, "{raw}");
        }
        for raw in ["none", "NONE", "", "  "] {
            let s = from_str(&format!("[general]\npause_hotkey = \"{raw}\"\n")).unwrap();
            assert_eq!(s.general.pause_hotkey, None, "{raw:?}");
        }
        let s = from_str("[general]\npause_hotkey = \" Ctrl+A \"\n").unwrap();
        assert_eq!(s.general.pause_hotkey, Some(KeyChord::new("Ctrl+A")));
    }
}

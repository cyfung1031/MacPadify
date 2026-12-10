//! Wire shape of `Settings` in protocol 2 (review CFG-01). The settings file's spellings
//! (`pause_hotkey = "none"`, `button = "primary"`) live in `mp_config::disk` and must not leak
//! into the JSON embedded in `Welcome` / `SetSettings`.

use mp_config::{KeyChord, MouseButton, Settings};
use mp_ipc::protocol::{UiToAgent, PROTOCOL_VERSION};
use serde_json::{json, Value};

#[test]
fn protocol_2_wire_spells_no_hotkey_as_null_and_buttons_as_mouse_buttons() {
    assert_eq!(PROTOCOL_VERSION, 2, "wire shape below is protocol 2");
    let mut s = Settings::default();
    s.general.pause_hotkey = None;
    s.dragging.button = MouseButton::Right;
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["general"]["pause_hotkey"], Value::Null);
    assert_eq!(v["dragging"]["button"], json!("right"));

    s.general.pause_hotkey = Some(KeyChord::new("Ctrl+Alt+Shift+T"));
    s.dragging.button = MouseButton::Left;
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["general"]["pause_hotkey"], json!("Ctrl+Alt+Shift+T"));
    assert_eq!(v["dragging"]["button"], json!("left"));
}

#[test]
fn v1_json_from_an_older_peer_decodes() {
    let mut v = serde_json::to_value(Settings::default()).unwrap();
    v["general"]["pause_hotkey"] = Value::Null;
    v["dragging"]["button"] = json!("right");
    let msg = json!({ "type": "set_settings", "settings": v });
    let decoded: UiToAgent =
        serde_json::from_value(msg).expect("SetSettings with a v1 Settings decodes");
    let UiToAgent::SetSettings { settings, seq } = decoded else {
        panic!("wrong message");
    };
    assert_eq!(seq, None, "an older UI sends no seq");
    assert_eq!(
        settings.general.pause_hotkey, None,
        "null is no hotkey, not a chord"
    );
    assert_eq!(settings.dragging.button, MouseButton::Right);
}

#[test]
fn settings_round_trip_through_json_unchanged() {
    for hotkey in [None, Some(KeyChord::new("Ctrl+P"))] {
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            let mut s = Settings::default();
            s.general.pause_hotkey = hotkey.clone();
            s.dragging.button = button;
            let text = serde_json::to_string(&s).unwrap();
            assert_eq!(serde_json::from_str::<Settings>(&text).unwrap(), s);
        }
    }
}

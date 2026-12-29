//! Replacing the global pause hotkey without losing the old one. Portable: registering is passed
//! in (`windows/hotkeys.rs` calls `RegisterHotKey`).

use mp_config::chord::Hotkey;

/// The two ids the pause hotkey alternates between, so a new one is registered before the old
/// one goes.
pub const PAUSE_HOTKEY_IDS: [i32; 2] = [1, 2];

/// Registers and unregisters hotkeys by id.
pub trait HotkeyApi {
    /// Registers `key` as `id`; the error is a system error code.
    fn register(&mut self, id: i32, key: Hotkey) -> Result<(), u32>;
    /// Removes the registration `id`.
    fn unregister(&mut self, id: i32);
}

/// The registered pause hotkey.
#[derive(Debug, Default)]
pub struct HotkeySlot {
    current: Option<(i32, Hotkey)>,
}

impl HotkeySlot {
    /// Nothing registered.
    pub const fn new() -> Self {
        HotkeySlot { current: None }
    }

    /// Makes `want` the only registered hotkey. When it cannot be registered (another program
    /// has it), the previous one keeps working and the error code is returned.
    pub fn set(&mut self, api: &mut impl HotkeyApi, want: Option<Hotkey>) -> Result<(), u32> {
        if self.current.map(|(_, key)| key) == want {
            return Ok(());
        }
        let next = match want {
            None => None,
            Some(key) => {
                let [a, b] = PAUSE_HOTKEY_IDS;
                let id = match self.current {
                    Some((used, _)) if used == a => b,
                    _ => a,
                };
                api.register(id, key)?;
                Some((id, key))
            }
        };
        if let Some((old, _)) = std::mem::replace(&mut self.current, next) {
            api.unregister(old);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const TAKEN: u32 = 1409;
    const A: Hotkey = Hotkey {
        modifiers: 2,
        key: 0x41,
    };
    const B: Hotkey = Hotkey {
        modifiers: 2,
        key: 0x42,
    };

    #[derive(Default)]
    struct Fake {
        registered: BTreeMap<i32, Hotkey>,
        elsewhere: Vec<Hotkey>,
    }

    impl HotkeyApi for Fake {
        fn register(&mut self, id: i32, key: Hotkey) -> Result<(), u32> {
            if self.elsewhere.contains(&key) || self.registered.values().any(|k| *k == key) {
                return Err(TAKEN);
            }
            assert!(self.registered.insert(id, key).is_none(), "id in use");
            Ok(())
        }
        fn unregister(&mut self, id: i32) {
            assert!(self.registered.remove(&id).is_some());
        }
    }

    fn keys(api: &Fake) -> Vec<Hotkey> {
        api.registered.values().copied().collect()
    }

    /// MP-23: valid A, occupied B, back to A: A works all along, once.
    #[test]
    fn an_occupied_replacement_keeps_the_old_hotkey() {
        let mut api = Fake {
            elsewhere: vec![B],
            ..Fake::default()
        };
        let mut slot = HotkeySlot::new();
        slot.set(&mut api, Some(A)).unwrap();
        assert_eq!(slot.set(&mut api, Some(B)), Err(TAKEN));
        assert_eq!(keys(&api), [A]);
        slot.set(&mut api, Some(A)).unwrap();
        assert_eq!(keys(&api), [A]);

        api.elsewhere.clear();
        slot.set(&mut api, Some(B)).unwrap();
        assert_eq!(keys(&api), [B]);
        slot.set(&mut api, Some(A)).unwrap();
        assert_eq!(keys(&api), [A]);
        slot.set(&mut api, None).unwrap();
        assert!(keys(&api).is_empty(), "cleared on purpose");
    }
}

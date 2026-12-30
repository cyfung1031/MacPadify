//! Settings: the single typed source of truth. Mirrors docs/SETTINGS_SPEC.md one-to-one.

#![warn(missing_docs)]

pub mod action;
pub mod chord;
pub mod disk;
pub mod migrate;
pub mod paths;
pub mod schema;
pub mod store;
pub mod system_plan;
pub mod validate;

pub use action::{Action, KeyChord, MouseButton, MouseClickKind, Shell, SystemAction};
pub use paths::{atomic_write, Paths};
pub use schema::*;
pub use store::{read_settings, LoadHealth, Loaded, SettingsStore, StoreError};
pub use system_plan::{
    binding_in_use, engine_takes_pinch, owns_two_finger_tap, runs_macpadify_pointer,
    runs_macpadify_scroll, uses_smart_zoom, uses_tap_four, uses_tap_three, windows_takes_pinch,
    SystemPlan, SystemTouchpadKey,
};
pub use validate::{normalize, Warning};

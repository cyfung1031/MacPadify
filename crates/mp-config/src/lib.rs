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

pub use action::{Action, KeyChord, MouseButton, MouseClickKind, SystemAction};
pub use paths::{atomic_write, Paths};
pub use schema::*;
pub use store::{SettingsStore, StoreError};
pub use system_plan::{
    runs_macpadify_pointer, runs_macpadify_scroll, SystemPlan, SystemTouchpadKey,
};
pub use validate::{normalize, Warning};

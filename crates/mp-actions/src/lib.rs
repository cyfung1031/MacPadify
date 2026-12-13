//! Gesture → output. Bindings, app rules, key chords, transfer curves.

#![warn(missing_docs)]

/// The chord grammar lives in mp-config, so settings validation can check chords too.
pub use mp_config::chord as keys;
pub mod mapper;
pub mod transfer;

pub use mapper::{ActionMapper, MapContext, Mapped};

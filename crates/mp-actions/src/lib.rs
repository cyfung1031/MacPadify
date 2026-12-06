//! Gesture → output. Bindings, app rules, key chords, transfer curves.

pub mod keys;
pub mod mapper;
pub mod transfer;

pub use mapper::{ActionMapper, MapContext, Mapped};

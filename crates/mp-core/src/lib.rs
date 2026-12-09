//! Pure shared types. No OS calls, no clocks, no threads.
//! See docs/ARCHITECTURE.md §3–4 and docs/GESTURE_ENGINE.md §2.

pub mod assembler;
pub mod device;
pub mod frame;
pub mod geom;
pub mod output;
pub mod record;
pub mod time;

pub use assembler::{FrameAssembler, LIFT_SILENCE};
pub use device::{AxisInfo, DeviceId, DeviceInfo, DeviceKey};
pub use frame::{
    Contact, ContactPhase, Contacts, Frame, RawContact, RawContacts, RawReport, MAX_CONTACTS,
};
pub use geom::{Direction, Vec2, MM_PER_INCH};
pub use output::{
    Button, CommandBatch, KeyStroke, OutputCommand, VirtualKey, MAX_COMMANDS_PER_EVENT,
};
pub use time::Micros;

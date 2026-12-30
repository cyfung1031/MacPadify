//! Pure shared types. No OS calls, no clocks, no threads.
//! See docs/ARCHITECTURE.md §3–4 and docs/GESTURE_ENGINE.md §2.

#![warn(missing_docs)]

pub mod assembler;
/// Device identity and axis geometry.
pub mod device;
/// Raw reports, assembled contacts and frames.
pub mod frame;
/// Millimetre vectors and directions.
pub mod geom;
pub mod output;
pub mod record;
/// Monotonic microsecond timestamps.
pub mod time;

pub use assembler::{FrameAssembler, LIFT_SILENCE, LIFT_SILENCE_PROVEN};
pub use device::{AxisInfo, DeviceId, DeviceInfo, DeviceKey};
pub use frame::{
    Contact, ContactPhase, Contacts, Frame, RawContact, RawContacts, RawReport, MAX_CONTACTS,
};
pub use geom::{Direction, Vec2, MM_PER_INCH};
pub use output::{
    Button, CommandBatch, DesktopSwipe, KeyStroke, LaunchCommand, OutputCommand, VirtualKey,
    MAX_COMMANDS_PER_EVENT,
};
pub use time::Micros;

/// Test support shared by the unit tests of this crate; not compiled into the library. There is
/// one global allocator per test binary, so the heap probe lives here for every module to use.
#[cfg(test)]
pub(crate) mod testkit {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCS: Cell<usize> = const { Cell::new(0) };
        static LARGEST: Cell<usize> = const { Cell::new(0) };
    }

    /// Counts heap requests made by the current thread, and the largest single request.
    struct Counting;

    #[global_allocator]
    static GLOBAL: Counting = Counting;

    fn note(size: usize) {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        let _ = LARGEST.try_with(|c| c.set(c.get().max(size)));
    }

    // Test-only allocator hook: the one place these tests need `unsafe`.
    #[allow(unsafe_code)]
    // SAFETY: each method forwards to `System` with its arguments unchanged, so `System`'s
    // guarantees carry over. The only addition is thread-local counters; `try_with` keeps them
    // from panicking during thread teardown, and they never allocate.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            note(layout.size());
            // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract (valid, non-zero-sized
            // layout), and `System` is the allocator that contract refers to.
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: the caller guarantees `ptr` came from `alloc`/`realloc` with this `layout`,
            // and both forwarded to `System`, so `System.dealloc` is the matching free.
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            note(new_size);
            // SAFETY: the caller guarantees `ptr` is a live allocation from this allocator with
            // `layout`, and `new_size` is valid for it; both are forwarded to `System` unchanged.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    /// Heap requests made by this thread so far.
    pub(crate) fn allocations() -> usize {
        ALLOCS.with(|c| c.get())
    }

    /// Largest single heap request made by this thread since the last [`reset_largest`].
    pub(crate) fn largest() -> usize {
        LARGEST.with(|c| c.get())
    }

    pub(crate) fn reset_largest() {
        LARGEST.with(|c| c.set(0));
    }

    /// Xorshift64 generator for reproducible property tests. No dependency, no global state.
    pub(crate) struct XorShift64(u64);

    impl XorShift64 {
        pub(crate) fn new(seed: u64) -> Self {
            // The state must never be zero, or the generator stays at zero.
            XorShift64(seed.max(1))
        }

        pub(crate) fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        /// Uniform-ish value in `0..n`. `n` must be non-zero.
        pub(crate) fn below(&mut self, n: u64) -> u64 {
            self.next_u64() % n
        }

        /// True with probability `percent` / 100.
        pub(crate) fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }

        pub(crate) fn pick<T: Copy>(&mut self, items: &[T]) -> T {
            items[self.below(items.len() as u64) as usize]
        }
    }
}

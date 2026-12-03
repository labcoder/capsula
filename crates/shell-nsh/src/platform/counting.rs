//! The test build's allocator: the system's, counting each thread's allocations, so a test can
//! say how many a step makes.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static MADE: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

/// One more request for memory on this thread: an allocation, zeroed or not, or a growth.
fn count() {
    // A thread being torn down has no cell left, so its last allocations go uncounted.
    MADE.try_with(|made| made.set(made.get().saturating_add(1)))
        .ok();
}

// SAFETY: every request goes to the system's allocator unchanged, and counting touches only a
// thread-local cell that needs no allocation of its own.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller's layout is forwarded unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller's layout is forwarded unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller's live pointer and its layout are forwarded unchanged.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        // SAFETY: the caller's live pointer, its layout and the new size are forwarded unchanged.
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// How many times this thread has asked for memory, a growth counted as one more.
pub(crate) fn made() -> u64 {
    MADE.with(Cell::get)
}

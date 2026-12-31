mod echo;
mod hush;
mod mic;
mod over;
mod ring;
mod speaker;
mod speech;
mod voice;
#[cfg(target_os = "macos")]
mod vpio;

pub use echo::{AVAILABLE as ECHO_CANCELLATION, Echo};
pub use mic::microphone_there;
pub use speaker::{Quiet, speakers_there};
pub use speech::{
    Ears, Ends, Hearing, Recognizer, SpeechFile, SpeechLanguage, SpeechModel, SpeechTiming,
    TinyAsrFiles,
};
pub use voice::{Mouth, VoiceFiles};

#[cfg(test)]
pub(crate) use alloc_guard::count_allocations;

#[cfg(test)]
mod alloc_guard {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static TRACKING: Cell<bool> = const { Cell::new(false) };
        static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
    }

    struct CountingAlloc;

    #[expect(
        unsafe_code,
        reason = "test global allocator counts heap allocations on real-time audio paths"
    )]
    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            TRACKING.with(|tracking| {
                if tracking.get() {
                    ALLOCATIONS.with(|count| count.set(count.get().saturating_add(1)));
                }
            });
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            TRACKING.with(|tracking| {
                if tracking.get() {
                    ALLOCATIONS.with(|count| count.set(count.get().saturating_add(1)));
                }
            });
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            TRACKING.with(|tracking| {
                if tracking.get() {
                    ALLOCATIONS.with(|count| count.set(count.get().saturating_add(1)));
                }
            });
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static GLOBAL: CountingAlloc = CountingAlloc;

    pub(crate) fn count_allocations<R>(f: impl FnOnce() -> R) -> (R, usize) {
        ALLOCATIONS.with(|count| count.set(0));
        TRACKING.with(|tracking| tracking.set(true));
        let result = f();
        TRACKING.with(|tracking| tracking.set(false));
        let count = ALLOCATIONS.with(Cell::get);
        (result, count)
    }
}

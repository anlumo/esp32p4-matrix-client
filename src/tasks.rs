//! Starting tasks with a deep stack, which is in the PSRAM.
//!
//! What runs during a call, most important first. Core 0 also draws:
//!
//! | priority | core 0 | core 1 |
//! |---|---|---|
//! | [`SOUND`] | Opus | echo canceller |
//! | [`MEDIA`] | | WebRTC and its sockets |
//! | 5 to 6 | VP8 decoder | camera |
//! | [`NORMAL`] | drawing | Matrix |
//!
//! Pictures of chats are decoded where there is time.

use std::ffi::{CStr, CString};
use std::io;
use std::thread::{Builder, JoinHandle};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::*;

/// Below the drivers of the radio.
pub const SOUND: u8 = 18;
/// Sound waits for it, but has a buffer.
pub const MEDIA: u8 = 10;
/// As important as drawing.
pub const NORMAL: u8 = 1;

#[derive(Clone, Copy)]
pub struct Task<'a> {
    /// For measurements (board/load.rs); up to 15 letters.
    pub name: &'a str,
    pub stack: usize,
    pub priority: u8,
    /// `None`: whichever has time.
    pub core: Option<Core>,
}

impl Task<'_> {
    pub fn spawn<T: Send + 'static>(
        self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<JoinHandle<T>> {
        self.with(|builder| builder.spawn(work))
    }

    /// Start a thread that becomes this task.
    pub fn with<T>(self, start: impl FnOnce(Builder) -> io::Result<T>) -> io::Result<T> {
        let name = CString::new(self.name)?;
        // SAFETY: ESP-IDF copies the name when the task starts, and forgets the settings
        // below.
        let name = unsafe { CStr::from_ptr(name.as_ptr()) };
        let config = ThreadSpawnConfiguration {
            name: Some(name),
            stack_size: self.stack,
            priority: self.priority,
            pin_to_core: self.core,
            stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
            ..Default::default()
        };
        config.set().map_err(io::Error::other)?;
        let builder = Builder::new().name(self.name.into());
        let started = start(builder.stack_size(self.stack));
        let _ = ThreadSpawnConfiguration::default().set();
        started
    }
}

/// Bytes of the calling task's stack that were never used.
pub fn unused_stack() -> usize {
    unsafe { uxTaskGetStackHighWaterMark(core::ptr::null_mut()) as usize }
}

/// ESP-IDF cleans up the thread-local values of a thread that ends (pthread_local_storage.c).
/// It forgets those without a destructor as they come, while other values still have theirs
/// to run. The standard library keeps the handle of the thread in such a value and wants to
/// drop it at the very end, so every thread left about 200 bytes behind, half of them in the
/// internal memory. This runs all destructors first.
mod cleanup {
    use core::ffi::c_void;
    use core::ptr::null_mut;

    use esp_idf_svc::sys::*;

    /// PTHREAD_TLS_INDEX
    const INDEX: BaseType_t = 0;

    /// `value_entry_t` and `key_entry_t`
    #[repr(C)]
    struct Value {
        key: u32,
        value: *mut c_void,
        next: *mut Value,
    }
    #[repr(C)]
    struct Key {
        key: u32,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
        next: *mut Key,
    }

    unsafe extern "C" {
        /// Only grows, at the front, unless a key is deleted. Nobody does that here.
        static s_keys: *mut Key;
        #[link_name = "__real_pthread_internal_local_storage_destructor_callback"]
        fn original(task: TaskHandle_t);
    }

    unsafe fn destructor(key: u32) -> Option<unsafe extern "C" fn(*mut c_void)> {
        unsafe {
            let mut known = s_keys;
            while !known.is_null() {
                if (*known).key == key {
                    return (*known).destructor;
                }
                known = (*known).next;
            }
        }
        None
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn __wrap_pthread_internal_local_storage_destructor_callback(
        task: TaskHandle_t,
    ) {
        unsafe {
            let first = pvTaskGetThreadLocalStoragePointer(task, INDEX).cast::<*mut Value>();
            let mut link = first;
            // A destructor may add and remove values, so start again after each one.
            while !link.is_null() && !(*link).is_null() {
                let entry = *link;
                let Some(destructor) = destructor((*entry).key) else {
                    link = &raw mut (*entry).next;
                    continue;
                };
                *link = (*entry).next;
                (*entry).next = null_mut();
                destructor((*entry).value);
                free(entry.cast());
                link = first;
            }
            original(task);
        }
    }
}

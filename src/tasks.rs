//! Starting tasks with a deep stack, which is in the PSRAM.
//!
//! What runs during a call, most important first. Core 0 also draws:
//!
//! | priority | core 0 | core 1 |
//! |---|---|---|
//! | [`SOUND`] | Opus | echo canceller |
//! | [`MEDIA`] | | WebRTC and its sockets |
//! | [`NORMAL`] | drawing | Matrix |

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
    pub core: Core,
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
            pin_to_core: Some(self.core),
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

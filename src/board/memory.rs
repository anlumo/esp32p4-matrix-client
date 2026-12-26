//! Large pieces of memory that the hardware reads and writes by itself.

use esp_idf_svc::sys::*;
use log::error;

/// Longest cache line on the way to the PSRAM.
const LINE: usize = 128;
/// `ESP_CACHE_MSYNC_FLAG_DIR_C2M`; the bindings do not have it.
const CACHE_TO_MEMORY: i32 = 1 << 2;
/// `ESP_CACHE_MSYNC_FLAG_DIR_M2C`
const MEMORY_TO_CACHE: i32 = 1 << 3;

/// Memory in the PSRAM that shares no cache line with anything else.
pub struct DmaBuffer {
    start: *mut u8,
    len: usize,
}

// SAFETY: it is plain memory with one owner.
unsafe impl Send for DmaBuffer {}
unsafe impl Sync for DmaBuffer {}

impl DmaBuffer {
    /// Filled with zeros, at least `len` bytes.
    pub fn new(len: usize) -> Result<Self, EspError> {
        let len = len.next_multiple_of(LINE);
        let caps = MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT;
        let start = unsafe { heap_caps_aligned_calloc(LINE, 1, len, caps) }.cast::<u8>();
        if start.is_null() {
            error!("no {} KB of PSRAM left", len / 1024);
            return Err(EspError::from_infallible::<ESP_ERR_NO_MEM>());
        }
        let buffer = Self { start, len };
        buffer.write_back();
        Ok(buffer)
    }

    pub fn start(&self) -> *mut u8 {
        self.start
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// To be called after changes by the CPU, before the hardware reads or writes.
    pub fn write_back(&self) {
        write_back(self);
    }

    /// To be called after the hardware has written, before the CPU reads. Otherwise parts
    /// can be from the last time.
    pub fn forget_cached(&self) {
        let rc = unsafe { esp_cache_msync(self.start.cast(), self.len, MEMORY_TO_CACHE) };
        let _ = super::check(rc, "read the memory again");
    }
}

/// `bytes` have to begin and end with a cache line.
pub fn write_back(bytes: &[u8]) {
    let start = bytes.as_ptr().cast_mut().cast();
    let rc = unsafe { esp_cache_msync(start, bytes.len(), CACHE_TO_MEMORY) };
    let _ = super::check(rc, "write back the cache");
}

impl core::ops::Deref for DmaBuffer {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: allocated with this length and set to zero.
        unsafe { core::slice::from_raw_parts(self.start, self.len) }
    }
}

impl core::ops::DerefMut for DmaBuffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and borrowed exclusively.
        unsafe { core::slice::from_raw_parts_mut(self.start, self.len) }
    }
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        unsafe { heap_caps_free(self.start.cast()) };
    }
}

//! What the Matrix client needs from the board: network, flash and tasks.

use p4m_core::channel::Sender;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys::*;
use log::{error, info};
use p4m_app::calls::{Camera, Hearing, Late, Picture, Player, Speaking};
use p4m_app::matrix::{Host, Matrix, Update};
use p4m_client::api::Http;
use p4m_core::kv::{Flash, Kv, StoreError};
use p4m_livekit::crypt::Codec;
use p4m_livekit::run::Net;

use crate::Event;
use crate::calls;
use crate::http::EspHttp;
use crate::net::EspNet;
use crate::tasks::{NORMAL, Task, unused_stack};
use crate::videos;

/// Encryption and JSON need deep stacks. They are in the PSRAM. Reading the stored
/// Olm sessions for a room key that arrived takes a little more than 128 KB.
const STACK: usize = 256 * 1024;

struct Board {
    http: Arc<EspHttp>,
    events: Sender<Event>,
}

impl Host for Board {
    fn http(&self) -> Arc<dyn Http> {
        self.http.clone()
    }

    fn spawn(&self, name: &'static str, work: Box<dyn FnOnce() + Send>) {
        // As important as drawing, and on the other core. During a call that one has less
        // time, and pictures take long.
        let core = (name != "pictures").then_some(Core::Core1);
        let task = Task {
            name,
            stack: STACK,
            priority: NORMAL,
            core,
        };
        let started = task.spawn(move || {
            work();
            let unused = unused_stack() / 1024;
            info!("task {name} is done, {unused} KB of stack unused");
        });
        started.expect("start a task");
    }

    fn report(&self, update: Update) {
        log_stack();
        let _ = self.events.send(Event::Matrix(update));
    }

    fn net(&self) -> Arc<dyn Net> {
        Arc::new(EspNet)
    }

    fn converse(&self, hearing: Hearing, speaking: Speaking) {
        calls::converse(hearing, speaking);
    }

    fn ring(&self, on: bool) {
        calls::ring(on);
    }

    fn camera(&self, send: Box<dyn FnMut(Picture) + Send>) -> Result<Box<dyn Camera>, String> {
        videos::camera(self.events.clone(), send)
    }

    fn late(&self) -> Late {
        videos::late()
    }

    fn plays(&self, codec: Codec) -> bool {
        codec == Codec::Vp8
    }

    fn player(&self, want_key_frame: Box<dyn FnMut() + Send>) -> Option<Box<dyn Player>> {
        videos::player(self.events.clone(), want_key_frame)
    }
}

/// Log how close a task of the client came to the end of its stack, when that is
/// closer than ever.
fn log_stack() {
    static LEAST: AtomicU32 = AtomicU32::new(u32::MAX);
    let thread = std::thread::current();
    let Some(name) = thread.name().filter(|name| *name != "main") else {
        return;
    };
    let unused = unused_stack() as u32 / 1024;
    if unused < LEAST.fetch_min(unused, Ordering::Relaxed) {
        info!("task {name}: {unused} KB of stack unused");
    }
}

pub fn start(device_name: String, events: Sender<Event>) -> Result<Matrix, StoreError> {
    let kv = Kv::open(Box::new(StorePartition::find()?))?;
    info!("storage: {} KB in use", kv.used() / 1024);
    let board = Board {
        http: Default::default(),
        events,
    };
    Ok(Matrix::start(Arc::new(board), Arc::new(kv), device_name))
}

/// Test builds have a login of their own, so that no test touches the user's.
const STORE: &core::ffi::CStr = if cfg!(feature = "remote") {
    c"store_test"
} else {
    c"store"
};

/// The partition for the login and the keys (partitions.csv).
struct StorePartition(*const esp_partition_t);
// SAFETY: a pointer to a constant table; the flash driver has its own lock.
unsafe impl Send for StorePartition {}

impl StorePartition {
    fn find() -> Result<Self, StoreError> {
        let partition = unsafe {
            esp_partition_find_first(
                esp_partition_type_t_ESP_PARTITION_TYPE_DATA,
                esp_partition_subtype_t_ESP_PARTITION_SUBTYPE_ANY,
                STORE.as_ptr(),
            )
        };
        if partition.is_null() {
            return Err(StoreError("no partition for it".into()));
        }
        Ok(Self(partition))
    }
}

fn check(rc: esp_err_t, what: &str) -> Result<(), StoreError> {
    EspError::convert(rc).map_err(|e| {
        error!("flash, {what}: {e}");
        StoreError(format!("{what}: {e}"))
    })
}

impl Flash for StorePartition {
    fn size(&self) -> usize {
        unsafe { (*self.0).size as usize }
    }

    fn read(&self, offset: usize, to: &mut [u8]) -> Result<(), StoreError> {
        let rc = unsafe { esp_partition_read(self.0, offset, to.as_mut_ptr().cast(), to.len()) };
        check(rc, "reading")
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StoreError> {
        let rc = unsafe { esp_partition_write(self.0, offset, data.as_ptr().cast(), data.len()) };
        check(rc, "writing")
    }

    fn erase(&mut self, offset: usize, len: usize) -> Result<(), StoreError> {
        check(
            unsafe { esp_partition_erase_range(self.0, offset, len) },
            "erasing",
        )
    }
}

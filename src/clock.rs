//! The clock. The board has no battery-backed one, so it starts at the time of the
//! build and is set over the network.

use std::sync::{Condvar, Mutex, Once};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use esp_idf_svc::sntp::EspSntp;
use esp_idf_svc::sys::{settimeofday, timeval};
use log::{info, warn};

/// How long a connection waits for the right time.
const PATIENCE: Duration = Duration::from_secs(8);

static IS_SET: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Certificates are checked against the clock, so it must not start in 1970.
pub fn start_at_build_time() {
    let build: u64 = env!("BUILD_UNIX_TIME").parse().unwrap_or(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    if now.map_or(0, |d| d.as_secs()) < build {
        let time = timeval {
            tv_sec: build as _,
            tv_usec: 0,
        };
        unsafe { settimeofday(&time, core::ptr::null()) };
    }
}

/// Ask a time server from now on. Needs the network.
pub fn start_sync() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let sntp = EspSntp::new_with_callback(&Default::default(), |time| {
            let (is_set, wake) = &IS_SET;
            if !std::mem::replace(&mut *is_set.lock().unwrap(), true) {
                info!("the clock is set: {} s since 1970", time.as_secs());
            }
            wake.notify_all();
        });
        match sntp {
            // It goes on for as long as the firmware runs.
            Ok(sntp) => std::mem::forget(sntp),
            Err(e) => warn!("no time server: {e}"),
        }
    });
}

/// Wait for the right time, but not forever: the time of the build may do.
pub fn wait() {
    let (is_set, wake) = &IS_SET;
    let guard = is_set.lock().unwrap();
    let (guard, _) = wake
        .wait_timeout_while(guard, PATIENCE, |is_set| !*is_set)
        .unwrap();
    if !*guard {
        warn!("no answer from the time server, going on without");
    }
}

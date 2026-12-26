//! Where a core spends its time: a timer notes at regular times which instruction of which
//! task it is about to run. tools/profile.py makes names from the addresses.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::fmt::Write;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys::*;

use crate::tasks::{SOUND, Task};

/// Not a divisor of anything that happens at regular times.
const PERIOD_US: u64 = 487;

struct Samples {
    /// Address, task, and where the function returns to if it has not called another one.
    list: Vec<[AtomicU32; 3]>,
    count: AtomicUsize,
}

unsafe extern "C" fn note(
    _: gptimer_handle_t,
    _: *const gptimer_alarm_event_data_t,
    samples: *mut c_void,
) -> bool {
    let address: u32;
    // SAFETY: nothing but reading. `run` waits until the timer is off before it drops them.
    let (samples, task, caller) = unsafe {
        core::arch::asm!("csrr {}, mepc", out(reg) address);
        let task = xTaskGetCurrentTaskHandle();
        // The first thing in there is where FreeRTOS has just saved the registers, and
        // `ra` is the second of them.
        let registers = *task.cast::<*const u32>();
        (&*samples.cast::<Samples>(), task, *registers.add(1))
    };
    let i = samples.count.fetch_add(1, Ordering::Relaxed);
    if let Some([to, of, from]) = samples.list.get(i) {
        to.store(address, Ordering::Relaxed);
        of.store(task as u32, Ordering::Relaxed);
        from.store(caller, Ordering::Relaxed);
    }
    false
}

fn collect(seconds: u32) -> Result<Samples, EspError> {
    let most = (u64::from(seconds) * 1_000_000 / PERIOD_US) as usize;
    let samples = Samples {
        list: (0..most).map(|_| Default::default()).collect(),
        count: AtomicUsize::new(0),
    };
    let config = gptimer_config_t {
        clk_src: soc_periph_gptimer_clk_src_t_GPTIMER_CLK_SRC_DEFAULT,
        direction: gptimer_count_direction_t_GPTIMER_COUNT_UP,
        resolution_hz: 1_000_000,
        ..Default::default()
    };
    let mut alarm = gptimer_alarm_config_t {
        alarm_count: PERIOD_US,
        ..Default::default()
    };
    alarm.flags.set_auto_reload_on_alarm(1);
    let calls = gptimer_event_callbacks_t {
        on_alarm: Some(note),
    };
    let mut timer = core::ptr::null_mut();
    unsafe {
        esp!(gptimer_new_timer(&config, &mut timer))?;
        let user = (&raw const samples).cast_mut().cast();
        esp!(gptimer_register_event_callbacks(timer, &calls, user))?;
        esp!(gptimer_set_alarm_action(timer, &alarm))?;
        esp!(gptimer_enable(timer))?;
        esp!(gptimer_start(timer))?;
        std::thread::sleep(Duration::from_secs(seconds.into()));
        esp!(gptimer_stop(timer))?;
        esp!(gptimer_disable(timer))?;
        esp!(gptimer_del_timer(timer))?;
    }
    Ok(samples)
}

/// One line: `task:address:caller:count` for all of `core`, separated by spaces.
pub fn run(core: Core, seconds: u32) -> String {
    // The interrupt comes on the core where it is set up.
    let task = Task {
        name: "profile",
        stack: 16 * 1024,
        priority: SOUND,
        core: Some(core),
    };
    let samples = task.spawn(move || collect(seconds.clamp(1, 30)));
    let samples = match samples.map(|task| task.join()) {
        Ok(Ok(Ok(samples))) => samples,
        other => return format!("no profile: {:?}", other.map(|_| ())),
    };
    let mut counts: HashMap<[u32; 3], u32> = HashMap::new();
    let count = samples.count.load(Ordering::Relaxed);
    for sample in samples.list.iter().take(count) {
        let key = sample.each_ref().map(|part| part.load(Ordering::Relaxed));
        *counts.entry(key).or_default() += 1;
    }
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut text = String::new();
    for ([address, task, caller], count) in counts {
        let name = names.entry(task).or_insert_with(|| {
            // SAFETY: a task that ran a moment ago. One that is over gives a wrong name.
            let name = unsafe { CStr::from_ptr(pcTaskGetName(task as TaskHandle_t)) };
            name.to_string_lossy().replace([' ', ':'], "_")
        });
        let _ = write!(text, "{name}:{address:x}:{caller:x}:{count} ");
    }
    text
}
